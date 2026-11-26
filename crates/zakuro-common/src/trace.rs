//! time stamps along a frame's way, from an input the host reads to its picture on the display, all on one steady clock,
//! to measure input latency and frame pacing from
//! ZAKURO_TRACE=file turns them on and names the file they go to, w/o it a stamp is one check and nothing more
//! taking a stamp only fills memory that's already there, a thread of its own writes them out, so no frame waits on the file
//! the file starts w/ the clock's name, then has a line per stamp: its time in nanoseconds, what it marks,
//! the emulated frame that was running or ran last, and a value (see Kind for each one's)

use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};

/// stamps the writer may have waiting, a frame takes about 30 and a controller's sticks a few thousand a second
const CAPACITY: usize = 32768;
/// how often the stamps go out to the file
const WRITE_EVERY: Duration = Duration::from_millis(100);

/// what a stamp marks
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// the kernel took in a controller's event, at the time it stamped the event w/,
    /// the value is 1 for a press, 0 for a release and 2 for a stick or trigger that moved
    KernelEvent,
    /// the host read that event, same value
    HostRead,
    /// the host read a report of the second display's touchscreen that put a finger down (1) or lifted it (0)
    TouchRead,
    /// an emulated frame starts, the value is the guest's tick
    FrameBegin,
    /// HID wrote the frame's sample for the game, the value is the buttons, w/ bit 32 set while the bottom screen is touched
    HidSample,
    /// the game handed the GPU a command list, the value is the guest's tick
    GxList,
    /// the game asked for a display transfer, same
    GxTransfer,
    /// the top screen was given a new picture to show, the value is its address
    SwapTop,
    /// the bottom screen was, same
    SwapBottom,
    /// the emulated frame is over, the screens refreshed, the value is the guest's tick
    FrameEnd,
    /// the frontend's loop comes round, the value is how many nanoseconds behind its schedule
    StepBegin,
    /// the frontend hands the screens to the presenter
    PresentBegin,
    /// the frontend leaves the frame unshown instead
    PresentSkipped,
    /// the presenter is done w/ the frame
    PresentDone,
    /// the presenter's wait for the GPU to finish an earlier frame is over
    FenceDone,
    /// it has an image of the window to draw in
    Acquired,
    /// it handed the frame's drawing to the GPU
    Submitted,
    /// it queued the window's present, the value is the present's number
    PresentQueued,
    /// it queued the second display's present, same number
    PanelQueued,
    /// the second display had no image free, the frame's picture goes unshown there
    PanelSkipped,
    /// the window's present w/ the number in the value reached the display
    Presented,
    /// the second display's did
    PanelPresented,
}

impl Kind {
    pub const ALL: [Kind; 22] = [
        Kind::KernelEvent,
        Kind::HostRead,
        Kind::TouchRead,
        Kind::FrameBegin,
        Kind::HidSample,
        Kind::GxList,
        Kind::GxTransfer,
        Kind::SwapTop,
        Kind::SwapBottom,
        Kind::FrameEnd,
        Kind::StepBegin,
        Kind::PresentBegin,
        Kind::PresentSkipped,
        Kind::PresentDone,
        Kind::FenceDone,
        Kind::Acquired,
        Kind::Submitted,
        Kind::PresentQueued,
        Kind::PanelQueued,
        Kind::PanelSkipped,
        Kind::Presented,
        Kind::PanelPresented,
    ];

    /// the word a stamp of this kind has in the file
    pub const fn name(self) -> &'static str {
        match self {
            Kind::KernelEvent => "kernel_event",
            Kind::HostRead => "host_read",
            Kind::TouchRead => "touch_read",
            Kind::FrameBegin => "frame_begin",
            Kind::HidSample => "hid_sample",
            Kind::GxList => "gx_list",
            Kind::GxTransfer => "gx_transfer",
            Kind::SwapTop => "swap_top",
            Kind::SwapBottom => "swap_bottom",
            Kind::FrameEnd => "frame_end",
            Kind::StepBegin => "step_begin",
            Kind::PresentBegin => "present_begin",
            Kind::PresentSkipped => "present_skipped",
            Kind::PresentDone => "present_done",
            Kind::FenceDone => "fence_done",
            Kind::Acquired => "acquired",
            Kind::Submitted => "submitted",
            Kind::PresentQueued => "present_queued",
            Kind::PanelQueued => "panel_queued",
            Kind::PanelSkipped => "panel_skipped",
            Kind::Presented => "presented",
            Kind::PanelPresented => "panel_presented",
        }
    }

    /// the kind a word in the file names
    pub fn named(name: &str) -> Option<Kind> {
        Kind::ALL.into_iter().find(|kind| kind.name() == name)
    }
}

/// the word a line has in a stamp's place when stamps were left out, its value is how many
pub const DROPPED: &str = "dropped";

struct Stamp {
    nanos: u64,
    kind: Kind,
    frame: u64,
    value: u64,
}

/// what the threads taking stamps and the one writing them share
struct Shared {
    /// the stamps taken since the writer last came by, never more than CAPACITY, so taking one never allocates
    waiting: Mutex<Vec<Stamp>>,
    /// stamps left out since then bc there was no room
    dropped: AtomicU64,
    /// the emulated frame that's running or ran last
    frame: AtomicU64,
    /// the program is about to end, the writer writes what's left and stops
    finished: AtomicBool,
}

impl Shared {
    fn new() -> Shared {
        Shared {
            waiting: Mutex::new(Vec::with_capacity(CAPACITY)),
            dropped: AtomicU64::new(0),
            frame: AtomicU64::new(0),
            finished: AtomicBool::new(false),
        }
    }

    fn stamp(&self, nanos: u64, kind: Kind, value: u64) {
        let frame = self.frame.load(Ordering::Relaxed);
        let mut waiting = self.waiting.lock().unwrap_or_else(PoisonError::into_inner);
        if waiting.len() < CAPACITY {
            waiting.push(Stamp { nanos, kind, frame, value });
        } else {
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// writes the waiting stamps out, spare is the empty room they leave behind for the next ones
    fn write(&self, out: &mut impl Write, spare: &mut Vec<Stamp>) -> std::io::Result<()> {
        std::mem::swap(&mut *self.waiting.lock().unwrap_or_else(PoisonError::into_inner), spare);
        let last = spare.last().map(|stamp| (stamp.nanos, stamp.frame));
        for stamp in spare.drain(..) {
            writeln!(out, "{} {} {} {}", stamp.nanos, stamp.kind.name(), stamp.frame, stamp.value)?;
        }
        let dropped = self.dropped.swap(0, Ordering::Relaxed);
        if let (Some((nanos, frame)), true) = (last, dropped > 0) {
            writeln!(out, "{nanos} {DROPPED} {frame} {dropped}")?;
        }
        out.flush()
    }
}

struct Trace {
    /// when the trace started, on the host's steady clock, and on the clock the file's times are on
    started: Instant,
    started_at: u64,
    shared: Arc<Shared>,
    writer: Mutex<Option<JoinHandle<()>>>,
}

impl Trace {
    fn start(path: &Path) -> std::io::Result<Trace> {
        let mut out = BufWriter::new(File::create(path)?);
        let (started, started_at) = (Instant::now(), monotonic());
        writeln!(out, "clock {}", if started_at == 0 { "steady" } else { "monotonic" })?;
        let shared = Arc::new(Shared::new());
        let theirs = shared.clone();
        let writer = std::thread::Builder::new().name("time stamps".to_owned()).spawn(move || {
            let mut spare = Vec::with_capacity(CAPACITY);
            loop {
                // read b4 the write, so what was stamped b4 the end gets written
                let finished = theirs.finished.load(Ordering::Acquire);
                if let Err(error) = theirs.write(&mut out, &mut spare) {
                    log::warn!("could not write the time stamps, {error}");
                    return;
                }
                if finished {
                    return;
                }
                std::thread::park_timeout(WRITE_EVERY);
            }
        })?;
        Ok(Trace { started, started_at, shared, writer: Mutex::new(Some(writer)) })
    }

    fn now(&self) -> u64 {
        self.started_at + self.started.elapsed().as_nanos() as u64
    }

    fn finish(&self) {
        self.shared.finished.store(true, Ordering::Release);
        if let Some(writer) = self.writer.lock().unwrap_or_else(PoisonError::into_inner).take() {
            writer.thread().unpark();
            if writer.join().is_err() {
                log::warn!("the thread writing the time stamps panicked");
            }
        }
    }
}

/// CLOCK_MONOTONIC in nanoseconds, the clock a display gives the times of its presents on, so the file's times are on it too
/// 0 where it isn't read, the file's times count from the trace's start then
#[cfg(all(target_os = "linux", target_pointer_width = "64"))]
fn monotonic() -> u64 {
    /// struct timespec as 64 bit Linux has it
    #[repr(C)]
    struct Timespec {
        seconds: i64,
        nanoseconds: i64,
    }
    extern "C" {
        fn clock_gettime(clock: i32, time: *mut Timespec) -> i32;
    }
    const CLOCK_MONOTONIC: i32 = 1;
    let mut time = Timespec { seconds: 0, nanoseconds: 0 };
    // safe bc time is a timespec for the call to fill
    if unsafe { clock_gettime(CLOCK_MONOTONIC, &mut time) } != 0 {
        return 0;
    }
    time.seconds as u64 * 1_000_000_000 + time.nanoseconds as u64
}

#[cfg(not(all(target_os = "linux", target_pointer_width = "64")))]
fn monotonic() -> u64 {
    0
}

/// the trace ZAKURO_TRACE asked for, started at the first stamp
fn trace() -> Option<&'static Trace> {
    static TRACE: OnceLock<Option<Trace>> = OnceLock::new();
    TRACE
        .get_or_init(|| {
            let path = std::env::var_os("ZAKURO_TRACE").filter(|path| !path.is_empty())?;
            let path = Path::new(&path);
            match Trace::start(path) {
                Ok(trace) => {
                    log::info!("writing time stamps to {}", path.display());
                    Some(trace)
                }
                Err(error) => {
                    log::warn!("could not write time stamps to {}, {error}", path.display());
                    None
                }
            }
        })
        .as_ref()
}

/// are time stamps taken, for what's only worth doing when they are
pub fn on() -> bool {
    trace().is_some()
}

/// marks that kind happened now, w/ its value
#[inline]
pub fn stamp(kind: Kind, value: u64) {
    if let Some(trace) = trace() {
        trace.shared.stamp(trace.now(), kind, value);
    }
}

/// marks that kind happened at a time on CLOCK_MONOTONIC, for what the display says about its past
pub fn stamp_at(nanos: u64, kind: Kind, value: u64) {
    if let Some(trace) = trace() {
        trace.shared.stamp(nanos, kind, value);
    }
}

/// marks the start of an emulated frame, the stamps from here on belong to it
pub fn begin_frame(frame: u64, tick: u64) {
    if let Some(trace) = trace() {
        trace.shared.frame.store(frame, Ordering::Relaxed);
        trace.shared.stamp(trace.now(), Kind::FrameBegin, tick);
    }
}

/// marks a controller's event the host just read, and when the kernel took it in
/// the kernel's time is on the wall clock, so both clocks are read here to place it on the trace's
pub fn input_read(kernel: SystemTime, value: u64) {
    let Some(trace) = trace() else { return };
    let (now, wall) = (trace.now(), SystemTime::now());
    // an event from after the read means the wall clock was set meanwhile, it stays after the read for the report to throw out
    let at = match wall.duration_since(kernel) {
        Ok(age) => now.saturating_sub(age.as_nanos() as u64),
        Err(ahead) => now + ahead.duration().as_nanos() as u64,
    };
    trace.shared.stamp(at, Kind::KernelEvent, value);
    trace.shared.stamp(now, Kind::HostRead, value);
}

/// writes out the stamps still waiting, b4 the program ends
pub fn finish() {
    if let Some(trace) = trace() {
        trace.finish();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// stamps come out a line each in the order taken, w/ the frame that was running, after the clock's name
    #[test]
    fn stamps_reach_the_file_in_order() {
        let path = std::env::temp_dir().join(format!("zakuro-trace-{}.txt", std::process::id()));
        let trace = Trace::start(&path).unwrap();
        trace.shared.stamp(5, Kind::StepBegin, 0);
        trace.shared.frame.store(7, Ordering::Relaxed);
        trace.shared.stamp(6, Kind::HidSample, 0x100);
        let now = trace.now();
        trace.shared.stamp(now, Kind::Presented, 3);
        trace.finish();
        let text = std::fs::read_to_string(&path).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert!(matches!(lines[0], "clock monotonic" | "clock steady"));
        assert_eq!(lines[1..], ["5 step_begin 0 0".to_owned(), "6 hid_sample 7 256".to_owned(), format!("{now} presented 7 3")]);
        let _ = std::fs::remove_file(path);
    }

    /// a stamp past what there's room for is counted and left out, the room never grows, and the file says how many were
    #[test]
    fn stamps_w_no_room_are_counted_not_kept() {
        let shared = Shared::new();
        let room = shared.waiting.lock().unwrap().capacity();
        for nanos in 0..CAPACITY as u64 + 3 {
            shared.stamp(nanos, Kind::GxList, 0);
        }
        assert_eq!(shared.waiting.lock().unwrap().len(), CAPACITY);
        assert_eq!(shared.waiting.lock().unwrap().capacity(), room);
        assert_eq!(shared.dropped.load(Ordering::Relaxed), 3);
        let (mut out, mut spare) = (Vec::new(), Vec::with_capacity(CAPACITY));
        shared.write(&mut out, &mut spare).unwrap();
        let text = String::from_utf8(out).unwrap();
        assert_eq!(text.lines().count(), CAPACITY + 1);
        assert_eq!(text.lines().last(), Some(format!("{} dropped 0 3", CAPACITY - 1).as_str()));
        assert!(shared.waiting.lock().unwrap().is_empty());
    }

    /// every kind has a word of its own in the file and is found again by it
    #[test]
    fn kinds_are_found_by_their_names() {
        for kind in Kind::ALL {
            assert_eq!(Kind::named(kind.name()), Some(kind));
        }
        assert_eq!(Kind::named(DROPPED), None);
    }
}
