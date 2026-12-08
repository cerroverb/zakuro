//! frames started by the display's refresh instead of by the clock alone, ZAKURO_DISPLAY_PACE
//! a frame starts as late b4 a refresh as its work takes, so what the controllers did is as new as it can be
//! when the picture goes up, and the picture's done right b4 the refresh that shows it
//! the display says when it showed a picture (Backend::wait_shown), those reports give its refresh and where the next ones fall

use std::time::{Duration, Instant};

/// reports of shown pictures the refresh gets measured from b4 frames start by it
const MEASURED: usize = 8;
/// reports closer together than this many seconds are of one refresh
const SAME_REFRESH: f64 = 0.002;
/// how far off the console's speed a game may run to have its frames start by the display
const SPEED_TOLERANCE: f64 = 0.02;
/// how much of a report's distance from where it was due moves the refresh's place, and its length
const PLACE_GAIN: f64 = 0.1;
const LENGTH_GAIN: f64 = 0.01;
/// a report this much of a refresh off isn't of the refresh it was due at, a picture replaced b4 it showed say
const STRAY: f64 = 0.25;
/// that many strays in a row and the refresh is somewhere else now, it gets measured again
const STRAYS: u32 = 8;
/// frames w/o a report after which a frame may start late to wait for one, frames that take about a refresh leave no time to wait in
const STARVED: u32 = 30;
/// frames w/o a report after which the refresh is lost, the display reports nothing anymore
const QUIET: u32 = 120;
/// the frames whose work time the next one's start allows for
const COSTS: usize = 8;
/// the pictures handed over last whose refreshes are remembered, to tell a report of one that showed late
const AIMED: usize = 4;
/// how far off a whole number of refreshes the gap between two reports may be, in refreshes
const GAP_TOLERANCE: f64 = 0.2;
/// how far behind its refreshes the game may fall b4 it starts over instead of running fast to catch up, like the clock's schedule
const CATCH_UP_LIMIT: Duration = Duration::from_millis(200);

pub struct DisplayPace {
    /// one frame of the console
    frame: Duration,
    /// how long b4 its refresh a picture is to be done, for the compositor to take it in time
    margin: Duration,
    /// how long the last frames took, from their start to their picture handed over
    costs: [Duration; COSTS],
    next_cost: usize,
    stage: Stage,
    /// the display's refresh was found not to fit the console's frames, said once
    refused: bool,
    tally: Tally,
}

enum Stage {
    /// when the display said it showed a picture, till there are enough to tell its refresh from
    Measuring(Vec<Instant>),
    Locked(Lock),
}

struct Lock {
    /// a refresh, where the reports place it
    refresh: Instant,
    /// seconds from a refresh to the next
    period: f64,
    /// refreshes a frame takes, 2 on a 120 Hz display
    per_frame: f64,
    /// the refresh the next frame's picture is for
    target: Option<Instant>,
    /// the refreshes the pictures handed over last were for, the newest first
    aimed: [Option<Instant>; AIMED],
    strays: u32,
    quiet: u32,
}

/// what a stretch of frames started by the display came to, for the log
#[derive(Default)]
pub struct Tally {
    /// pictures the display reported, and those it showed a refresh or more after the one they were for
    reported: u32,
    late: u32,
    /// the most a report was off where the refresh was due, in seconds
    off: f64,
    /// seconds a refresh takes, and a frame's start b4 its refresh
    period: f64,
    lead: f64,
}

impl std::fmt::Display for Tally {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "frames start {:.1} ms before a refresh, {:.3} ms apart, {} of {} pictures showed late, the reports were off by {:.2} ms at most",
            self.lead * 1e3,
            self.period * 1e3,
            self.late,
            self.reported,
            self.off * 1e3
        )
    }
}

/// seconds from one moment to another, negative when the other came first
fn seconds(from: Instant, to: Instant) -> f64 {
    match to.checked_duration_since(from) {
        Some(after) => after.as_secs_f64(),
        None => -from.duration_since(to).as_secs_f64(),
    }
}

/// a moment that many seconds after another, b4 it when negative
fn moved(from: Instant, seconds: f64) -> Instant {
    let by = Duration::from_secs_f64(seconds.abs());
    if seconds < 0.0 { from.checked_sub(by).unwrap_or(from) } else { from + by }
}

impl Lock {
    /// the refresh nearest a moment
    fn refresh_near(&self, at: Instant) -> Instant {
        moved(self.refresh, (seconds(self.refresh, at) / self.period).round() * self.period)
    }

    /// the first refresh at a moment or after it
    fn refresh_from(&self, at: Instant) -> Instant {
        moved(self.refresh, (seconds(self.refresh, at) / self.period).ceil() * self.period)
    }
}

impl DisplayPace {
    /// frames of the console's length, each done `margin` b4 the refresh that shows it
    pub fn new(frame: Duration, margin: Duration) -> DisplayPace {
        DisplayPace {
            frame,
            margin,
            costs: [Duration::ZERO; COSTS],
            next_cost: 0,
            stage: Stage::Measuring(Vec::new()),
            refused: false,
            tally: Tally::default(),
        }
    }

    /// the frames so far don't count anymore, after a pause or fast forward, the next one is for the first refresh it can make
    pub fn restart(&mut self) {
        if let Stage::Locked(lock) = &mut self.stage {
            lock.target = None;
            lock.aimed = [None; AIMED];
        }
    }

    /// a frame took this long, from its start to its picture handed over
    pub fn spent(&mut self, cost: Duration) {
        self.costs[self.next_cost] = cost;
        self.next_cost = (self.next_cost + 1) % COSTS;
    }

    /// how long b4 its refresh a frame starts, the longest of the last frames plus the margin
    fn lead(&self) -> Duration {
        self.costs.iter().copied().max().unwrap_or_default() + self.margin
    }

    /// how fast the game runs against the console, a frame per refresh (or per two) instead of per frame time
    /// its sound plays that much faster too, so no more of it waits than usual
    pub fn speed(&self) -> f64 {
        match &self.stage {
            Stage::Locked(lock) => self.frame.as_secs_f64() / (lock.per_frame * lock.period),
            Stage::Measuring(_) => 1.0,
        }
    }

    /// when the frame after the one just done starts, none while the refresh isn't known, then frames keep to the clock
    pub fn next_start(&mut self, now: Instant) -> Option<Instant> {
        let lead = self.lead();
        let Stage::Locked(lock) = &mut self.stage else { return None };
        lock.quiet += 1;
        if lock.quiet > QUIET {
            log::debug!(target: "zakuro::pace", "the display reported no picture for {QUIET} frames, frames keep to the clock while its refresh is measured again");
            self.stage = Stage::Measuring(Vec::new());
            return None;
        }
        let step = Duration::from_secs_f64(lock.per_frame * lock.period);
        lock.aimed.rotate_right(1);
        lock.aimed[0] = lock.target;
        let target = match lock.target {
            Some(target) if target + step + CATCH_UP_LIMIT >= now + lead => target + step,
            _ => lock.refresh_from(now + lead),
        };
        lock.target = Some(target);
        self.tally.period = lock.period;
        self.tally.lead = lead.as_secs_f64();
        Some(target.checked_sub(lead).unwrap_or(now))
    }

    /// when the next frame starts, as next_start said, moved by what the display reported since
    pub fn start(&self) -> Option<Instant> {
        let Stage::Locked(lock) = &self.stage else { return None };
        lock.target.and_then(|target| target.checked_sub(self.lead()))
    }

    /// how long past the next frame's start the wait for the display's report may run, a frame started late now and then
    /// keeps the refresh's place when no report came in time for a while
    pub fn patience(&self) -> Duration {
        match &self.stage {
            Stage::Locked(lock) if lock.quiet >= STARVED => Duration::from_secs_f64(lock.period / 2.0),
            _ => Duration::ZERO,
        }
    }

    /// the display showed a picture at this moment, the one handed over that many pictures b4 the newest
    pub fn shown(&mut self, at: Instant, newer: usize) {
        match &mut self.stage {
            Stage::Measuring(reports) => {
                // reports far apart say little about a refresh, the game was stopped between them
                if reports.last().is_some_and(|last| seconds(*last, at) > 4.0 * self.frame.as_secs_f64()) {
                    reports.clear();
                }
                reports.push(at);
                if reports.len() == MEASURED {
                    self.lock();
                }
            }
            Stage::Locked(lock) => {
                lock.quiet = 0;
                let since = seconds(lock.refresh, at);
                let refreshes = (since / lock.period).round();
                if refreshes < 1.0 {
                    return;
                }
                let error = since - refreshes * lock.period;
                if error.abs() > lock.period * STRAY {
                    lock.strays += 1;
                    if lock.strays >= STRAYS {
                        log::debug!(target: "zakuro::pace", "the display's refresh moved, frames keep to the clock while it is measured again");
                        self.stage = Stage::Measuring(vec![at]);
                    }
                    return;
                }
                lock.strays = 0;
                let due = moved(lock.refresh, refreshes * lock.period);
                lock.refresh = moved(due, error * PLACE_GAIN);
                lock.period += error / refreshes * LENGTH_GAIN;
                lock.target = lock.target.map(|target| lock.refresh_near(target));
                self.tally.reported += 1;
                self.tally.off = self.tally.off.max(error.abs());
                let late = match lock.aimed.get(newer) {
                    Some(aimed) => aimed.is_some_and(|aimed| seconds(aimed, due) > lock.period / 2.0),
                    None => true,
                };
                self.tally.late += late as u32;
                let speed = self.frame.as_secs_f64() / (lock.per_frame * lock.period);
                if (speed - 1.0).abs() > SPEED_TOLERANCE {
                    self.stage = Stage::Measuring(vec![at]);
                }
            }
        }
    }

    /// works the refresh out of the reports gathered and has frames start by it from now on,
    /// when a whole number of refreshes makes about a frame of the console
    fn lock(&mut self) {
        let Stage::Measuring(reports) = &self.stage else { return };
        let (first, last) = (reports[0], reports[reports.len() - 1]);
        // reports come a whole number of refreshes apart, so a refresh is the longest time all the gaps are multiples of,
        // the shortest gap or a part of it
        let gaps: Vec<f64> = reports.windows(2).map(|pair| seconds(pair[0], pair[1])).filter(|gap| *gap > SAME_REFRESH).collect();
        let shortest = gaps.iter().copied().fold(f64::INFINITY, f64::min);
        let fits = |refresh: f64| gaps.iter().all(|gap| (gap / refresh - (gap / refresh).round()).abs() <= GAP_TOLERANCE);
        let Some(rough) = (1..=4).map(|part| shortest / part as f64).find(|refresh| refresh.is_finite() && fits(*refresh)) else {
            self.stage = Stage::Measuring(Vec::new());
            return;
        };
        let refreshes: f64 = gaps.iter().map(|gap| (gap / rough).round()).sum();
        let period = seconds(first, last) / refreshes;
        let frame = self.frame.as_secs_f64();
        let per_frame = (frame / period).round().max(1.0);
        let speed = frame / (per_frame * period);
        if (speed - 1.0).abs() > SPEED_TOLERANCE {
            if !self.refused {
                log::warn!(
                    "the display refreshes every {:.2} ms and no whole number of refreshes makes a frame's {:.2} ms, frames keep to the clock",
                    period * 1e3,
                    frame * 1e3
                );
            }
            self.refused = true;
            self.stage = Stage::Measuring(Vec::new());
            return;
        }
        self.refused = false;
        log::info!(
            "frames start by the display's refresh, every {:.3} ms, {per_frame} to a frame, the game and its sound run {:+.2}% off the console's speed",
            period * 1e3,
            (speed - 1.0) * 1e2
        );
        self.stage = Stage::Locked(Lock { refresh: last, period, per_frame, target: None, aimed: [None; AIMED], strays: 0, quiet: 0 });
    }

    /// what the frames since the last call came to, none while they keep to the clock or the display reported nothing
    pub fn tally(&mut self) -> Option<Tally> {
        let tally = std::mem::take(&mut self.tally);
        (matches!(self.stage, Stage::Locked(_)) && tally.reported > 0).then_some(tally)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// one frame of the console, and the margin the tests leave b4 a refresh
    const FRAME: Duration = Duration::from_nanos(16_713_681);
    const MARGIN: Duration = Duration::from_millis(3);
    const MS: f64 = 1e-3;

    /// a display that refreshes every period, shows a picture at the first refresh at least latch after it was handed over,
    /// and reports that some time after the refresh, by the frame's number
    struct Display {
        first: Instant,
        period: f64,
        latch: f64,
        delay: Box<dyn Fn(usize) -> f64>,
    }

    impl Display {
        fn new(hz: f64, latch: f64, delay: impl Fn(usize) -> f64 + 'static) -> Display {
            Display { first: Instant::now(), period: 1.0 / hz, latch, delay: Box::new(delay) }
        }

        fn shows(&self, handed: Instant) -> Instant {
            moved(self.first, ((seconds(self.first, handed) + self.latch) / self.period).ceil() * self.period)
        }

        /// which of its refreshes a moment is
        fn refresh(&self, at: Instant) -> i64 {
            (seconds(self.first, at) / self.period).round() as i64
        }
    }

    struct Frame {
        start: Instant,
        handed: Instant,
        shown: Instant,
        /// started by the display's refresh, not by the clock
        paced: bool,
    }

    /// frames run like the frontend's loop runs them, each starts when it's due or as soon as the one b4 is done, takes its cost
    /// and hands its picture over, and the display's report of a picture comes in if the wait for the next start lasts till then
    fn run(pace: &mut DisplayPace, display: &Display, frames: usize, cost: impl Fn(usize) -> Duration) -> Vec<Frame> {
        let mut due = display.first + Duration::from_millis(5);
        let mut now = due;
        let mut ran = Vec::new();
        // the pictures the display wasn't heard of yet, and when its report of each comes
        let mut unheard = std::collections::VecDeque::new();
        for index in 0..frames {
            if now > due + CATCH_UP_LIMIT {
                due = now;
            }
            let start = now.max(due);
            let handed = start + cost(index);
            pace.spent(cost(index));
            due += FRAME;
            let paced = pace.next_start(handed).map(|start| due = start).is_some();
            let shown = display.shows(handed);
            unheard.push_back((index, moved(shown, (display.delay)(index))));
            now = handed;
            // a report that came b4 the wait says nothing of when, the wait is for the oldest one still to come
            unheard.retain(|(_, report)| *report > now);
            if let Some((reported, report)) = unheard.front().copied().filter(|(_, report)| *report < due + pace.patience()) {
                unheard.pop_front();
                pace.shown(report, index - reported);
                due = pace.start().unwrap_or(due);
                now = report;
            }
            ran.push(Frame { start, handed, shown, paced });
        }
        ran
    }

    /// the game works every other frame, like one at 30 frames a second
    fn work_and_idle(index: usize) -> Duration {
        Duration::from_millis(if index % 2 == 0 { 5 } else { 1 })
    }

    /// a number from 0 to 1 that looks random, the same for the same frame every run
    fn noise(index: usize) -> f64 {
        (index as u32).wrapping_mul(2_654_435_761).wrapping_add(12345) as f64 / u32::MAX as f64
    }

    #[test]
    fn frames_start_right_b4_the_refresh_that_shows_them() {
        let display = Display::new(60.0, 1.0 * MS, |_| 0.5 * MS);
        let mut pace = DisplayPace::new(FRAME, MARGIN);
        let frames = run(&mut pace, &display, 600, work_and_idle);
        assert!(frames[60..].iter().all(|frame| frame.paced), "the refresh is known after a second");
        for pair in frames[60..].windows(2) {
            assert_eq!(display.refresh(pair[1].shown) - display.refresh(pair[0].shown), 1, "a frame to a refresh");
        }
        for (index, frame) in frames.iter().enumerate().skip(60) {
            // the display's reports come half a ms after its refreshes, so the frames aim half a ms late, inside the margin
            let slack = seconds(frame.handed, frame.shown) / MS;
            let lead = seconds(frame.start, frame.shown) / MS;
            if index % 2 == 0 {
                assert!((2.2..=2.8).contains(&slack), "a working frame's picture was done {slack:.2} ms before its refresh");
            }
            assert!((7.2..=7.8).contains(&lead), "the frame started {lead:.2} ms before its refresh");
        }
        let speed = pace.speed();
        assert!((speed - 1.00282).abs() < 0.0003, "a frame to a refresh at 60 Hz runs the game {speed} times as fast");
        let tally = pace.tally().expect("frames start by the display");
        assert_eq!(tally.late, 0);
        assert!(tally.reported > 500);
    }

    #[test]
    fn reports_that_come_unevenly_still_place_the_refresh() {
        let display = Display::new(59.95, 1.0 * MS, |index| (0.2 + 0.6 * noise(index)) * MS);
        let mut pace = DisplayPace::new(FRAME, MARGIN);
        let frames = run(&mut pace, &display, 1200, work_and_idle);
        for (index, pair) in frames[120..].windows(2).enumerate() {
            assert!(pair[1].paced);
            assert_eq!(display.refresh(pair[1].shown) - display.refresh(pair[0].shown), 1, "a frame to a refresh");
            let slack = seconds(pair[1].handed, pair[1].shown) / MS;
            if index % 2 == 1 {
                assert!((1.9..=2.9).contains(&slack), "a working frame's picture was done {slack:.2} ms before its refresh");
            }
        }
        assert_eq!(pace.tally().expect("frames start by the display").late, 0);
    }

    #[test]
    fn a_slow_frame_is_made_up_for() {
        let display = Display::new(60.0, 1.0 * MS, |_| 0.5 * MS);
        let mut pace = DisplayPace::new(FRAME, MARGIN);
        let cost = |index: usize| if index == 300 { Duration::from_millis(40) } else { work_and_idle(index) };
        let frames = run(&mut pace, &display, 400, cost);
        // which refresh shows which frame, the same after the hitch as b4 it
        let ahead = |index: usize| display.refresh(frames[index].shown) - index as i64;
        assert_eq!(ahead(380), ahead(280), "no frame was dropped to catch up");
        assert_eq!(frames[301].start, frames[300].handed, "the frame after a slow one starts at once");
        // the slow frame's time stops counting once it's out of the last few, and frames start late b4 their refresh again
        let lead = seconds(frames[380].start, frames[380].shown) / MS;
        assert!((7.2..=7.8).contains(&lead), "started {lead:.2} ms before its refresh");
    }

    #[test]
    fn a_120_hz_display_shows_a_frame_every_other_refresh() {
        let display = Display::new(120.0, 1.0 * MS, |_| 0.5 * MS);
        let mut pace = DisplayPace::new(FRAME, MARGIN);
        let frames = run(&mut pace, &display, 400, work_and_idle);
        for pair in frames[60..].windows(2) {
            assert!(pair[1].paced);
            assert_eq!(display.refresh(pair[1].shown) - display.refresh(pair[0].shown), 2);
        }
        assert!((pace.speed() - 1.00282).abs() < 0.0003);
    }

    #[test]
    fn a_display_no_frames_fit_keeps_them_on_the_clock() {
        for hz in [50.0, 75.0, 90.0, 144.0] {
            let display = Display::new(hz, 1.0 * MS, |_| 0.5 * MS);
            let mut pace = DisplayPace::new(FRAME, MARGIN);
            let frames = run(&mut pace, &display, 400, work_and_idle);
            assert!(frames.iter().all(|frame| !frame.paced), "{hz} Hz");
            assert_eq!(pace.speed(), 1.0);
            // by the clock, a frame every frame time
            let took = seconds(frames[0].start, frames[399].start);
            assert!((took - 399.0 * FRAME.as_secs_f64()).abs() < 1.0 * MS, "{hz} Hz");
        }
    }

    #[test]
    fn frames_go_back_to_the_clock_when_the_reports_stop() {
        let display = Display::new(60.0, 1.0 * MS, |index| if index < 200 { 0.5 * MS } else { 1e6 });
        let mut pace = DisplayPace::new(FRAME, MARGIN);
        let frames = run(&mut pace, &display, 500, work_and_idle);
        assert!(frames[60..200 + QUIET as usize].iter().all(|frame| frame.paced));
        assert!(frames[202 + QUIET as usize..].iter().all(|frame| !frame.paced));
        assert_eq!(pace.speed(), 1.0);
    }

    #[test]
    fn frames_w_no_time_to_wait_in_still_keep_the_refresh() {
        // a frame's work and the margin take more than a refresh, so each frame starts b4 the display reports the one b4 it
        let display = Display::new(60.0, 1.0 * MS, |_| 0.5 * MS);
        let mut pace = DisplayPace::new(FRAME, MARGIN);
        let frames = run(&mut pace, &display, 1200, |_| Duration::from_millis(14));
        // on the clock the waits are short too, so the reports to measure the refresh from take a few seconds to come
        for pair in frames[400..].windows(2) {
            assert!(pair[1].paced);
            assert_eq!(display.refresh(pair[1].shown) - display.refresh(pair[0].shown), 1, "a frame to a refresh");
        }
        assert_eq!(pace.tally().expect("frames start by the display").late, 0);
    }

    #[test]
    fn pictures_done_too_close_to_the_refresh_count_as_late() {
        // a compositor that wants a picture 4 ms early, w/ a margin of 3
        let display = Display::new(60.0, 4.0 * MS, |_| 0.5 * MS);
        let mut pace = DisplayPace::new(FRAME, MARGIN);
        let frames = run(&mut pace, &display, 300, |_| Duration::from_millis(5));
        // each report comes after the next frame started, during the wait after that one, and still places the refresh
        assert!(frames[60..].iter().all(|frame| frame.paced));
        let tally = pace.tally().expect("frames start by the display");
        assert!(tally.late > 200 && tally.late + 2 >= tally.reported, "{} of {} late", tally.late, tally.reported);
    }

    /// a pace that knows a display's refresh, 60 Hz from the moment given
    fn locked(first: Instant) -> DisplayPace {
        let mut pace = DisplayPace::new(FRAME, MARGIN);
        for refresh in 0..MEASURED {
            pace.shown(moved(first, refresh as f64 / 60.0), 0);
        }
        pace
    }

    #[test]
    fn reports_of_one_refresh_tell_no_refresh() {
        let first = Instant::now();
        let mut pace = DisplayPace::new(FRAME, MARGIN);
        for _ in 0..3 * MEASURED {
            pace.shown(first, 0);
        }
        assert_eq!(pace.next_start(moved(first, 20.0 * MS)), None);
        assert_eq!(pace.speed(), 1.0);
    }

    #[test]
    fn a_stray_report_moves_nothing_and_many_start_over() {
        let first = Instant::now();
        let mut pace = locked(first);
        let now = moved(first, 7.0 / 60.0 + 1.0 * MS);
        pace.next_start(now).expect("the refresh is known");
        let start = pace.start();
        // a picture replaced b4 it showed gets reported right away, anywhere in a refresh
        pace.shown(moved(first, 8.0 / 60.0 + 6.0 * MS), 0);
        assert_eq!(pace.start(), start);
        for refresh in 9..9 + STRAYS as usize {
            pace.shown(moved(first, refresh as f64 / 60.0 + 6.0 * MS), 0);
        }
        assert_eq!(pace.next_start(moved(first, 20.0 / 60.0)), None, "the refresh gets measured again");
    }

    #[test]
    fn after_a_restart_the_next_frame_is_for_the_first_refresh_it_can_make() {
        let first = Instant::now();
        let mut pace = locked(first);
        pace.spent(Duration::from_millis(5));
        let start = pace.next_start(moved(first, 7.0 / 60.0 + 1.0 * MS)).expect("the refresh is known");
        assert!((seconds(first, start) - (8.0 / 60.0 - 8.0 * MS)).abs() < 1e-6);
        // a second of fast forward later, the refreshes missed meanwhile aren't owed
        pace.restart();
        let now = moved(first, 68.0 / 60.0 + 10.0 * MS);
        let start = pace.next_start(now).expect("the refresh is known");
        assert!((seconds(first, start) - (70.0 / 60.0 - 8.0 * MS)).abs() < 1e-6);
        assert!(start > now);
    }
}
