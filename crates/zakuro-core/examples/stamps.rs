//! `cargo run -p zakuro-core --example stamps -- <trace> [pictures]`
//! reads the time stamps ZAKURO_TRACE=file wrote and prints, for each press, the stages its way to the display took,
//! then how even the frames were
//! pictures says which new picture of the top screen shows a press, counted from the game's frame that read it,
//! 2 w/o it, for a game that hands a frame's drawing to the GPU as its next frame starts and shows it as that one ends
//! `cargo test -p zakuro-core --example stamps` runs its tests

use std::collections::{BTreeMap, HashMap};

use zakuro_common::trace::{Kind, DROPPED};

/// an emulated frame in nanoseconds, about 16.71 ms
const FRAME: f64 = zakuro_core::CYCLES_PER_FRAME as f64 * 1e9 / zakuro_core::kernel::thread::CPU_CLOCK_HZ as f64;
/// the command lists of one of the game's frames come within a fraction of a ms of guest time,
/// one that comes later than this after the last starts the game's next frame
const LIST_GAP: u64 = zakuro_core::CYCLES_PER_FRAME / 2;
/// a press whose event took longer than this from the kernel to the host is left out, the wall clock was set or the loop stood still
const LONGEST_READ: i64 = 100_000_000;
/// how many ms behind its schedule the frontend's loop starts the schedule over, its CATCH_UP_LIMIT
const CATCH_UP_LIMIT: f64 = 200.0;

struct Stamp {
    nanos: u64,
    kind: Kind,
    frame: u64,
    value: u64,
}

/// the points on a press's way, each stage runs from one to the next:
/// the kernel takes the event in, the host reads it, HID samples it for the game, the game's frame that reads it starts,
/// the screen takes the picture that shows it, the presenter queues that picture's present, the display shows it
const POINTS: [&str; 7] = ["kernel", "read", "hid", "game", "latch", "queued", "shown"];
const KERNEL: usize = 0;
const READ: usize = 1;
const HID: usize = 2;
const GAME: usize = 3;
const LATCH: usize = 4;
const QUEUED: usize = 5;
const SHOWN: usize = 6;

struct Press {
    frame: u64,
    /// the buttons that went down, bit 32 is a touch
    pressed: u64,
    /// when it passed each point, as far as the trace has them
    at: [Option<u64>; POINTS.len()],
    /// emulated frames from the game's frame that read it to the frame whose end showed its picture
    frames: Option<u64>,
}

impl Press {
    fn stage(&self, from: usize) -> Option<i64> {
        Some(self.at[from + 1]? as i64 - self.at[from]? as i64)
    }

    /// from the first point the trace has to the last
    fn total(&self) -> i64 {
        let mut known = self.at.iter().flatten();
        let first = *known.next().expect("a press has its HID sample");
        known.last().map_or(0, |&last| last as i64 - first as i64)
    }

    /// the kernel's time for it can't be right
    fn rejected(&self) -> bool {
        self.stage(KERNEL).is_some_and(|read| !(0..=LONGEST_READ).contains(&read))
    }

    /// does the trace go on till its picture
    fn whole(&self) -> bool {
        self.at[LATCH].is_some()
    }
}

/// the presses a controller made, when the kernel took each in (where the trace has that) and when the host read it
/// an event is stamped twice in a row, w/ the kernel's time and the host's, so this takes the stamps in the order written
fn controller_presses(stamps: &[Stamp]) -> Vec<(Option<u64>, u64)> {
    let mut presses = Vec::new();
    let mut kernel = None;
    for stamp in stamps {
        match stamp.kind {
            Kind::KernelEvent => kernel = Some(stamp.nanos).filter(|_| stamp.value == 1),
            Kind::HostRead if stamp.value == 1 => presses.push((kernel.take(), stamp.nanos)),
            _ => {}
        }
    }
    presses.sort_by_key(|&(_, host)| host);
    presses
}

/// every press HID sampled and its way from there, stamps sorted by time, w/ what controller_presses found
fn presses(stamps: &[Stamp], controller: &[(Option<u64>, u64)], pictures: usize) -> Vec<Press> {
    let of = |kind: Kind| stamps.iter().filter(move |stamp| stamp.kind == kind);
    let touches: Vec<u64> = of(Kind::TouchRead).filter(|stamp| stamp.value == 1).map(|stamp| stamp.nanos).collect();
    // the first command list of each of the game's frames, the game reads its pad right after handing that over
    let mut games: Vec<&Stamp> = Vec::new();
    let mut last_list = None;
    for list in of(Kind::GxList) {
        if last_list.is_none_or(|last| list.value.saturating_sub(last) > LIST_GAP) {
            games.push(list);
        }
        last_list = Some(list.value);
    }
    let swaps: Vec<&Stamp> = of(Kind::SwapTop).collect();
    // a presenter that doesn't stamp its presents has queued one when it returns
    let mut queued: Vec<&Stamp> = of(Kind::PresentQueued).collect();
    if queued.is_empty() {
        queued = of(Kind::PresentDone).collect();
    }
    let mut shown: HashMap<u64, u64> = HashMap::new();
    for stamp in of(Kind::Presented) {
        shown.entry(stamp.value).or_insert(stamp.nanos);
    }

    let mut presses = Vec::new();
    let (mut held, mut sampled) = (0, 0);
    for sample in of(Kind::HidSample) {
        let pressed = sample.value & !held;
        if pressed != 0 {
            let mut at = [None; POINTS.len()];
            at[HID] = Some(sample.nanos);
            // the host read it between the sample b4 and this one
            let since = |read: u64| read > sampled && read <= sample.nanos;
            if pressed as u32 != 0 {
                if let Some(&(kernel, host)) = controller.iter().rev().find(|&&(_, host)| since(host)) {
                    (at[KERNEL], at[READ]) = (kernel, Some(host));
                }
            } else if let Some(&touch) = touches.iter().rev().find(|&&touch| since(touch)) {
                at[READ] = Some(touch);
            }
            let game = games.get(games.partition_point(|game| game.nanos < sample.nanos));
            let latch = game.and_then(|game| swaps.get(swaps.partition_point(|swap| swap.nanos < game.nanos) + pictures - 1));
            let present = latch.and_then(|latch| queued.get(queued.partition_point(|present| present.nanos < latch.nanos)));
            at[GAME] = game.map(|game| game.nanos);
            at[LATCH] = latch.map(|latch| latch.nanos);
            at[QUEUED] = present.map(|present| present.nanos);
            at[SHOWN] = present.filter(|present| present.kind == Kind::PresentQueued).and_then(|present| shown.get(&present.value).copied());
            let frames = game.zip(latch).map(|(game, latch)| latch.frame - game.frame);
            presses.push(Press { frame: sample.frame, pressed, at, frames });
        }
        (held, sampled) = (sample.value, sample.nanos);
    }
    presses
}

fn main() {
    let mut args = std::env::args().skip(1);
    let Some(path) = args.next() else {
        eprintln!("usage: stamps <trace> [pictures]");
        std::process::exit(2);
    };
    let pictures: usize = args.next().and_then(|a| a.parse().ok()).unwrap_or(2).max(1);
    let (clock, mut stamps, dropped) = read(&path);
    let controller = controller_presses(&stamps);
    stamps.sort_by_key(|stamp| stamp.nanos);
    let presses = presses(&stamps, &controller, pictures);
    let of = |kind: Kind| stamps.iter().filter(move |stamp| stamp.kind == kind);

    let span = stamps.first().zip(stamps.last()).map_or(0.0, |(first, last)| (last.nanos - first.nanos) as f64 / 1e9);
    println!("--- {path} ---");
    println!("{} stamps over {span:.1} s on the {clock} clock, {dropped} left out for lack of room", stamps.len());

    println!("\n--- presses, the picture that shows one is new top picture {pictures} after the game's frame that read it, in ms ---");
    print!("{:>7} {:>9}", "frame", "pressed");
    for stage in 0..POINTS.len() - 1 {
        print!(" {:>13}", format!("{}>{}", POINTS[stage], POINTS[stage + 1]));
    }
    println!(" {:>6} {:>9}", "frames", "total");
    for press in &presses {
        print!("{:>7} {:>9x}", press.frame, press.pressed);
        for stage in 0..POINTS.len() - 1 {
            print!(" {:>13}", press.stage(stage).map_or("-".to_owned(), |time| format!("{:.3}", time as f64 / 1e6)));
        }
        let note = if press.rejected() {
            "  left out, the kernel's time is off"
        } else if !press.whole() {
            "  left out, the trace ends b4 its picture"
        } else {
            ""
        };
        println!(" {:>6} {:>9.3}{note}", press.frames.map_or("-".to_owned(), |frames| frames.to_string()), press.total() as f64 / 1e6);
    }
    let counted: Vec<&Press> = presses.iter().filter(|press| !press.rejected() && press.whole()).collect();
    let rejected = presses.iter().filter(|press| press.rejected()).count();
    println!(
        "{} presses, {} counted, {rejected} left out for the kernel's time, {} for a trace that ends b4 their picture",
        presses.len(),
        counted.len(),
        presses.len() - counted.len() - rejected
    );
    heading("stage");
    for stage in 0..POINTS.len() - 1 {
        let times = counted.iter().filter_map(|press| press.stage(stage)).map(|time| time as f64 / 1e6).collect();
        row(&format!("{}>{}", POINTS[stage], POINTS[stage + 1]), times);
    }
    row("total", counted.iter().map(|press| press.total() as f64 / 1e6).collect());
    let mut frames: BTreeMap<u64, u32> = BTreeMap::new();
    for press in &counted {
        *frames.entry(press.frames.unwrap_or(0)).or_default() += 1;
    }
    println!("emulated frames from the game's frame to its picture: {}", tally(&frames));

    /// what an emulated frame took, emulating and then showing it
    struct Work {
        begin: u64,
        emulating: Option<u64>,
        present_begin: Option<u64>,
        presenting: Option<u64>,
    }
    let mut works: BTreeMap<u64, Work> = BTreeMap::new();
    for stamp in &stamps {
        match stamp.kind {
            Kind::FrameBegin => {
                works.insert(stamp.frame, Work { begin: stamp.nanos, emulating: None, present_begin: None, presenting: None });
            }
            Kind::FrameEnd => {
                if let Some(work) = works.get_mut(&stamp.frame) {
                    work.emulating = Some(stamp.nanos - work.begin);
                }
            }
            // only the first showing is the frame's, the frame is shown again while the game stands still
            Kind::PresentBegin => {
                if let Some(work) = works.get_mut(&stamp.frame).filter(|work| work.present_begin.is_none()) {
                    work.present_begin = Some(stamp.nanos);
                }
            }
            Kind::PresentDone => {
                if let Some(work) = works.get_mut(&stamp.frame).filter(|work| work.presenting.is_none()) {
                    work.presenting = work.present_begin.map(|begin| stamp.nanos - begin);
                }
            }
            _ => {}
        }
    }
    println!("\n--- frames, in ms ---");
    heading("");
    row("emulating", works.values().filter_map(|work| work.emulating).map(|time| time as f64 / 1e6).collect());
    row("showing", works.values().filter_map(|work| work.presenting).map(|time| time as f64 / 1e6).collect());
    let late: Vec<f64> = of(Kind::StepBegin).map(|stamp| stamp.value as f64 / 1e6).collect();
    if late.is_empty() {
        println!("the frames ran one after another w/ no schedule, as the boot example runs them");
    } else {
        let starts_over = late.iter().filter(|&&late| late > CATCH_UP_LIMIT).count();
        row("step late", late.into_iter().filter(|&late| late <= CATCH_UP_LIMIT).collect());
        println!("steps over {CATCH_UP_LIMIT} ms late, where the schedule starts over: {starts_over}");
        // frame starts against the console's grid, for each frame that follows the one b4 it
        let begins: Vec<(u64, u64)> = works.iter().map(|(&frame, work)| (frame, work.begin)).collect();
        let apart = begins.windows(2).filter(|pair| pair[1].0 == pair[0].0 + 1).map(|pair| (pair[1].1 as f64 - pair[0].1 as f64) / 1e6);
        row("start to start", apart.clone().collect());
        row("off the grid", apart.map(|apart| (apart - FRAME / 1e6).abs()).collect());
    }
    // frames that took more than their 16.71 ms, by how long
    let mut slow: Vec<(f64, u64)> = works
        .iter()
        .map(|(&frame, work)| ((work.emulating.unwrap_or(0) + work.presenting.unwrap_or(0)) as f64 / 1e6, frame))
        .filter(|&(took, _)| took > FRAME / 1e6)
        .collect();
    let class = |from: f64, to: f64| slow.iter().filter(|&&(took, _)| took >= from && took < to).count();
    println!(
        "slow frames, emulating and showing over {:.2} ms: {} of {}, up to 20 ms {}, 20 to 25 ms {}, 25 to 33 ms {}, over 33 ms {}",
        FRAME / 1e6,
        slow.len(),
        works.len(),
        class(0.0, 20.0),
        class(20.0, 25.0),
        class(25.0, 33.0),
        class(33.0, f64::INFINITY)
    );
    slow.sort_by(|a, b| b.0.total_cmp(&a.0));
    let worst: Vec<String> = slow.iter().take(10).map(|(took, frame)| format!("{frame}:{took:.1}")).collect();
    println!("the slowest, frame:ms: {}", worst.join(" "));
    println!("frames left unshown: {}", of(Kind::PresentSkipped).count());
    let swaps: Vec<u64> = of(Kind::SwapTop).map(|stamp| stamp.frame).collect();
    let mut gaps: BTreeMap<u64, u32> = BTreeMap::new();
    for pair in swaps.windows(2) {
        *gaps.entry(pair[1].saturating_sub(pair[0])).or_default() += 1;
    }
    println!("emulated frames from one new top picture to the next: {}", tally(&gaps));

    println!("\n--- from one present to the next, in ms ---");
    heading("");
    for (name, kind) in [
        ("window queued", Kind::PresentQueued),
        ("window shown", Kind::Presented),
        ("panel queued", Kind::PanelQueued),
        ("panel shown", Kind::PanelPresented),
    ] {
        let at: Vec<u64> = of(kind).map(|stamp| stamp.nanos).collect();
        row(name, at.windows(2).map(|pair| (pair[1] - pair[0]) as f64 / 1e6).collect());
    }
    println!("presents the second display had no image for: {}", of(Kind::PanelSkipped).count());
}

/// the trace's clock, its stamps in the order written, and how many it says were left out
fn read(path: &str) -> (String, Vec<Stamp>, u64) {
    let text = std::fs::read_to_string(path).unwrap_or_else(|error| fail(path, &format!("could not be read, {error}")));
    let mut lines: Vec<&str> = text.lines().collect();
    // a run that was killed can end in the middle of a line
    if !text.ends_with('\n') && lines.pop().is_some() {
        println!("the last line is cut short and left out");
    }
    let clock = lines.first().and_then(|line| line.strip_prefix("clock ")).unwrap_or_else(|| fail(path, "does not start with a clock line"));
    let (mut stamps, mut dropped) = (Vec::with_capacity(lines.len()), 0);
    for (number, line) in lines.iter().enumerate().skip(1) {
        let fields: Vec<&str> = line.split(' ').collect();
        let parsed = || -> Option<(u64, &str, u64, u64)> {
            let [nanos, kind, frame, value] = fields[..] else { return None };
            Some((nanos.parse().ok()?, kind, frame.parse().ok()?, value.parse().ok()?))
        };
        let (nanos, kind, frame, value) = parsed().unwrap_or_else(|| fail(path, &format!("line {} is no stamp: {line}", number + 1)));
        match Kind::named(kind) {
            Some(kind) => stamps.push(Stamp { nanos, kind, frame, value }),
            None if kind == DROPPED => dropped += value,
            None => fail(path, &format!("line {} marks something unknown: {line}", number + 1)),
        }
    }
    (clock.to_owned(), stamps, dropped)
}

fn fail(path: &str, what: &str) -> ! {
    eprintln!("{path} {what}");
    std::process::exit(1);
}

/// the names of what row prints
fn heading(name: &str) {
    println!("{name:<14} {:>5} {:>8} {:>7} {:>8} {:>8} {:>8} {:>8} {:>8} {:>8}", "count", "mean", "+-95%", "spread", "least", "median", "90%", "99%", "most");
}

/// prints what a list of times comes to, nothing when it's empty: their count, the mean w/ its 95 % interval,
/// the standard deviation, the least, the median, the 90th and 99th percentile and the most
fn row(name: &str, mut times: Vec<f64>) {
    if times.is_empty() {
        return;
    }
    times.sort_by(f64::total_cmp);
    let mean = times.iter().sum::<f64>() / times.len() as f64;
    let spread = deviation(&times, mean);
    let interval = 1.96 * spread / (times.len() as f64).sqrt();
    let at = |part: f64| times[((times.len() - 1) as f64 * part) as usize];
    println!(
        "{name:<14} {:>5} {mean:>8.3} {interval:>7.3} {spread:>8.3} {:>8.3} {:>8.3} {:>8.3} {:>8.3} {:>8.3}",
        times.len(),
        at(0.0),
        at(0.5),
        at(0.9),
        at(0.99),
        at(1.0)
    );
}

/// the standard deviation of times around their mean
fn deviation(times: &[f64], mean: f64) -> f64 {
    if times.len() < 2 {
        return 0.0;
    }
    (times.iter().map(|time| (time - mean).powi(2)).sum::<f64>() / (times.len() - 1) as f64).sqrt()
}

/// how often each number came up, as `2 (830 times)`
fn tally(counts: &BTreeMap<u64, u32>) -> String {
    let counts: Vec<String> = counts.iter().map(|(number, times)| format!("{number} ({times} times)")).collect();
    counts.join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: u64 = 1_000_000;

    fn stamp(nanos: u64, kind: Kind, frame: u64, value: u64) -> Stamp {
        Stamp { nanos, kind, frame, value }
    }

    /// a game that works every other frame, 20 frames of it from time 0: each frame's HID sample at its start,
    /// the game's five command lists 2 ms into every even frame, the new picture at the end of that frame, 4 ms in,
    /// its present queued a ms later w/ the frame's number and shown at the next multiple of 16 ms
    /// buttons says what each frame's sample holds
    fn played(buttons: impl Fn(u64) -> u64) -> Vec<Stamp> {
        let mut stamps = Vec::new();
        for frame in 0..20 {
            let begin = frame * 17 * MS;
            stamps.push(stamp(begin, Kind::FrameBegin, frame, frame * zakuro_core::CYCLES_PER_FRAME));
            stamps.push(stamp(begin, Kind::HidSample, frame, buttons(frame)));
            if frame % 2 == 0 {
                for list in 0..5 {
                    let tick = frame * zakuro_core::CYCLES_PER_FRAME + 1_000_000 + list * 20_000;
                    stamps.push(stamp(begin + 2 * MS + list * 100_000, Kind::GxList, frame, tick));
                }
                stamps.push(stamp(begin + 4 * MS, Kind::SwapTop, frame, 0x1800_0000 + frame));
            }
            stamps.push(stamp(begin + 4 * MS, Kind::FrameEnd, frame, (frame + 1) * zakuro_core::CYCLES_PER_FRAME));
            stamps.push(stamp(begin + 5 * MS, Kind::PresentQueued, frame, frame + 1));
            stamps.push(stamp((begin + 5 * MS).next_multiple_of(16 * MS), Kind::Presented, frame, frame + 1));
        }
        stamps
    }

    /// a press goes from the kernel's time for it over the host's read, the HID sample and the game's frame that reads it
    /// to the second new picture after that, its present and the time the display showed it, and the stages add up to the whole
    #[test]
    fn a_press_is_followed_to_its_picture() {
        // A from frame 4 on, taken in by the kernel 3 ms b4 the host read it at the frame's start
        let mut stamps = played(|frame| u64::from(frame >= 4));
        stamps.push(stamp(4 * 17 * MS - 3 * MS, Kind::KernelEvent, 3, 1));
        stamps.push(stamp(4 * 17 * MS - 20_000, Kind::HostRead, 3, 1));
        let controller = controller_presses(&stamps);
        stamps.sort_by_key(|stamp| stamp.nanos);
        let presses = presses(&stamps, &controller, 2);
        assert_eq!(presses.len(), 1);
        let press = &presses[0];
        let hid = 4 * 17 * MS;
        // frame 4 is one the game works in, its picture comes at the end of frame 6 and is queued a ms later
        let (latch, queued) = (6 * 17 * MS + 4 * MS, 6 * 17 * MS + 5 * MS);
        assert_eq!(
            press.at,
            [Some(hid - 3 * MS), Some(hid - 20_000), Some(hid), Some(hid + 2 * MS), Some(latch), Some(queued), Some(queued.next_multiple_of(16 * MS))]
        );
        assert_eq!((press.frame, press.pressed, press.frames), (4, 1, Some(2)));
        assert_eq!((0..POINTS.len() - 1).filter_map(|stage| press.stage(stage)).sum::<i64>(), press.total());
        assert!(!press.rejected() && press.whole());
    }

    /// a press sampled in a frame the game idles in waits for the game's next frame, and w/ pictures at 1 the first new picture counts
    #[test]
    fn a_press_waits_for_the_games_next_frame() {
        let mut stamps = played(|frame| u64::from(frame >= 5) << 32);
        stamps.push(stamp(5 * 17 * MS - MS, Kind::TouchRead, 4, 1));
        stamps.sort_by_key(|stamp| stamp.nanos);
        let presses = presses(&stamps, &[], 1);
        let press = &presses[0];
        assert_eq!(press.pressed, 1 << 32);
        assert_eq!((press.at[KERNEL], press.at[READ]), (None, Some(5 * 17 * MS - MS)));
        assert_eq!((press.at[GAME], press.at[LATCH], press.frames), (Some(6 * 17 * MS + 2 * MS), Some(6 * 17 * MS + 4 * MS), Some(0)));
    }

    /// a press whose picture the trace doesn't reach is told apart, and so is one whose kernel time lies after its read
    #[test]
    fn presses_that_cant_be_counted_are_told_apart() {
        let mut stamps = played(|frame| u64::from(frame >= 18));
        stamps.push(stamp(18 * 17 * MS + MS, Kind::KernelEvent, 17, 1));
        stamps.push(stamp(18 * 17 * MS - MS, Kind::HostRead, 17, 1));
        let controller = controller_presses(&stamps);
        stamps.sort_by_key(|stamp| stamp.nanos);
        let presses = presses(&stamps, &controller, 2);
        assert!(presses[0].rejected());
        assert!(!presses[0].whole());
    }
}
