// ------------ Graphics Devices Tests ------------
// The surface key ranges, the rules and the devices' life through a fake seam that fails what a test asks and writes down every call, so
// nothing here needs a graphics card.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;

use windows::Win32::Foundation::{E_FAIL, E_INVALIDARG, E_OUTOFMEMORY};
use windows::Win32::Graphics::Dxgi::DXGI_ERROR_INVALID_CALL;

use super::*;
use crate::thread::seat;

#[derive(Default)]
struct Book {
    attempts: Vec<bool>,
    fail_create: VecDeque<HRESULT>,
    next_check: Option<HRESULT>,
    broken: bool,
    calls: Vec<String>,
    wakes: Vec<Wake>,
    serial: isize,
}

struct Fake(Rc<RefCell<Book>>);

impl Calls for Fake {
    fn create(&mut self, warp: bool, _: Option<&Compositor>, wake: Wake) -> Result<Made, HRESULT> {
        let mut book = self.0.borrow_mut();
        book.attempts.push(warp);
        if let Some(code) = book.fail_create.pop_front() {
            return Err(code);
        }
        book.serial += 1;
        book.wakes.push(wake);
        let serial = book.serial;
        Ok(Made { gpu: None, watch: Some(Watch { event: serial, wait: serial, cookie: serial as u32, wake: 0 }) })
    }

    fn removed_reason(&self, _: &Made) -> HRESULT {
        self.0.borrow_mut().next_check.take().unwrap_or(S_OK)
    }

    fn trim(&self, _: &Made) -> Result<(), HRESULT> {
        let mut book = self.0.borrow_mut();
        book.calls.push("trim".to_string());
        if book.broken {
            Err(E_FAIL)
        } else {
            Ok(())
        }
    }

    fn unregister_device(&self, _: &Made, cookie: u32) {
        self.0.borrow_mut().calls.push(format!("unregister device {cookie}"));
    }

    fn unregister_wait(&self, watch: &Watch) -> bool {
        let mut book = self.0.borrow_mut();
        book.calls.push(format!("unregister wait {}", watch.wait));
        !book.broken
    }

    fn close_event(&self, event: isize) -> bool {
        let mut book = self.0.borrow_mut();
        book.calls.push(format!("close event {event}"));
        !book.broken
    }
}

#[derive(Default)]
struct Heard(Vec<u32>);

fn heard(ui: &mut Ui, number: u32) {
    ui.slot::<Heard>().0.push(number);
}

fn fake() -> (Devices, Rc<RefCell<Book>>, Notice) {
    let book = Rc::new(RefCell::new(Book::default()));
    seat::take();
    let notice = Notice { poster: seat::enter(|ui| ui.poster()), removed: heard };
    (Devices::with(Box::new(Fake(book.clone()))), book, notice)
}

fn number(devices: &mut Devices) -> Option<u32> {
    devices.current().map(|generation| generation.number())
}

fn ms(at: Instant, ms: u64) -> Instant {
    at + Duration::from_millis(ms)
}

struct Lines;

thread_local! {
    static LOGGED: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

impl log::Log for Lines {
    fn enabled(&self, _: &log::Metadata) -> bool {
        true
    }

    fn log(&self, record: &log::Record) {
        LOGGED.with(|logged| logged.borrow_mut().push(record.args().to_string()));
    }

    fn flush(&self) {}
}

static LINES: Lines = Lines;

fn listen() {
    let _ = log::set_logger(&LINES);
    log::set_max_level(log::LevelFilter::Trace);
    LOGGED.with(|logged| logged.borrow_mut().clear());
}

fn logged() -> Vec<String> {
    LOGGED.with(|logged| logged.borrow().clone())
}

#[test]
fn pictures_glass_shadows_nodes_and_handed_surfaces_never_share_a_key() {
    use std::collections::HashSet;
    let mut seen = HashSet::new();
    for count in 0..64u64 {
        assert!(seen.insert(picture_key(count)), "picture {count}");
        assert!(seen.insert(pane_key(count)), "pane {count}");
    }
    for (serial, index) in [(0, 0), (1, 1), (7, 9), (u32::MAX, u32::MAX), (1 << 30, 3)] {
        assert!(seen.insert(node_key(serial, index)), "node {serial} {index}");
    }
    assert!(!seen.contains(&HANDED_KEY));
    assert_ne!(pane_key(KEY_RANGE - 2), HANDED_KEY);
    assert_ne!(pane_key(KEY_RANGE - 1), HANDED_KEY);
    assert!(node_key(u32::MAX, u32::MAX) < PICTURE_KEYS);
    assert_eq!(node_key(7, 9), (7 << 32) | 9);
}

#[test]
fn the_five_loss_codes_mean_lost_and_others_mean_a_bug() {
    for code in LOSS_CODES {
        assert_eq!(classify(code), Health::Lost, "{code}");
    }
    assert_eq!(classify(S_OK), Health::Fine);
    for code in [E_FAIL, E_INVALIDARG, E_OUTOFMEMORY, E_NOTIMPL, DXGI_ERROR_INVALID_CALL] {
        assert_eq!(classify(code), Health::Bug, "{code}");
    }
}

#[test]
fn many_failed_draws_in_one_turn_rebuild_the_devices_once() {
    let (mut devices, book, notice) = fake();
    let start = Instant::now();
    devices.update(true, start, None, &notice);
    assert_eq!(number(&mut devices), Some(1));
    for _ in 0..5 {
        assert_eq!(devices.failed(DXGI_ERROR_DEVICE_REMOVED), Health::Lost);
    }
    assert_eq!(devices.failed(E_INVALIDARG), Health::Bug);
    devices.update(true, ms(start, 16), None, &notice);
    assert_eq!(number(&mut devices), Some(2));
    devices.update(true, ms(start, 32), None, &notice);
    assert_eq!(number(&mut devices), Some(2));
    assert_eq!(book.borrow().attempts.len(), 2);
    book.borrow_mut().next_check = Some(DXGI_ERROR_DEVICE_HUNG);
    devices.update(true, ms(start, 48), None, &notice);
    assert_eq!(number(&mut devices), Some(3));
    assert_eq!(book.borrow().attempts.len(), 3);
}

#[test]
fn three_losses_in_a_minute_hold_the_rebuild_until_the_minute_passes() {
    let (mut devices, book, notice) = fake();
    let start = Instant::now();
    devices.update(true, start, None, &notice);
    for (at, expected) in [(1_000, Some(2)), (10_000, Some(3)), (20_000, None)] {
        devices.failed(DXGI_ERROR_DEVICE_RESET);
        devices.update(true, ms(start, at), None, &notice);
        assert_eq!(number(&mut devices), expected);
    }
    assert_eq!(devices.wake_at(), Some(ms(start, 61_000)));
    devices.update(true, ms(start, 60_999), None, &notice);
    assert_eq!(number(&mut devices), None);
    devices.update(true, ms(start, 61_000), None, &notice);
    assert_eq!(number(&mut devices), Some(4));
    assert_eq!(book.borrow().attempts.len(), 4);
    let losses = [start, ms(start, 5_000), ms(start, 30_000), ms(start, 50_000)];
    assert_eq!(hold_until(&losses[..2], ms(start, 50_000)), None);
    assert_eq!(hold_until(&losses, ms(start, 55_000)), Some(ms(start, 65_000)));
    assert_eq!(hold_until(&losses, ms(start, 65_000)), None);
}

#[test]
fn a_failed_creation_retries_after_250_ms_1_s_3_s_then_5_s() {
    assert_eq!(
        (1..=6).map(retry_after).collect::<Vec<_>>(),
        [250, 1_000, 3_000, 5_000, 5_000, 5_000].map(Duration::from_millis)
    );
    let (mut devices, book, notice) = fake();
    book.borrow_mut().fail_create = VecDeque::from([E_FAIL; 5]);
    let start = Instant::now();
    let mut at = 0;
    for wait in [250, 1_000, 3_000, 5_000, 5_000] {
        devices.update(true, ms(start, at), None, &notice);
        assert_eq!(devices.wake_at(), Some(ms(start, at + wait)));
        devices.update(true, ms(start, at + wait - 1), None, &notice);
        at += wait;
    }
    devices.update(true, ms(start, at), None, &notice);
    assert_eq!(number(&mut devices), Some(1));
    assert_eq!(book.borrow().attempts, vec![false, false, false, true, true, true]);
    assert_eq!(devices.wake_at(), None);
}

#[test]
fn devices_are_released_after_the_quiet_period() {
    let (mut devices, book, notice) = fake();
    let start = Instant::now();
    devices.set_hold(Duration::from_secs(30));
    devices.update(true, start, None, &notice);
    devices.drew(start);
    assert_eq!(devices.wake_at(), Some(ms(start, 1_000)));
    devices.update(true, ms(start, 1_000), None, &notice);
    assert_eq!(book.borrow().calls, vec!["trim"]);
    devices.update(false, ms(start, 2_000), None, &notice);
    assert_eq!(devices.wake_at(), Some(ms(start, 32_000)));
    devices.update(false, ms(start, 31_999), None, &notice);
    assert_eq!(number(&mut devices), Some(1));
    devices.update(false, ms(start, 32_000), None, &notice);
    assert_eq!(number(&mut devices), None);
    assert_eq!(book.borrow().calls.len(), 4);
    assert_eq!(devices.wake_at(), None);
    devices.update(true, ms(start, 40_000), None, &notice);
    assert_eq!(number(&mut devices), Some(2));
}

#[test]
fn nothing_is_rebuilt_while_nothing_needs_pixels() {
    let (mut devices, book, notice) = fake();
    let start = Instant::now();
    devices.update(true, start, None, &notice);
    devices.failed(DXGI_ERROR_DEVICE_REMOVED);
    devices.update(false, ms(start, 100), None, &notice);
    assert_eq!(number(&mut devices), None);
    devices.update(false, ms(start, 60_000), None, &notice);
    assert_eq!(book.borrow().attempts.len(), 1);
    assert_eq!(devices.wake_at(), None);
    devices.update(true, ms(start, 61_000), None, &notice);
    assert_eq!(number(&mut devices), Some(2));
}

#[test]
fn a_removal_notice_from_an_old_generation_is_ignored() {
    let (mut devices, book, notice) = fake();
    let start = Instant::now();
    devices.update(true, start, None, &notice);
    devices.failed(D2DERR_RECREATE_TARGET);
    devices.update(true, ms(start, 10), None, &notice);
    assert_eq!(number(&mut devices), Some(2));
    (book.borrow().wakes[0])();
    seat::enter(|_| {});
    let first = seat::enter(|ui| std::mem::take(&mut ui.slot::<Heard>().0));
    assert_eq!(first, vec![1]);
    for number in first {
        devices.removed(number);
    }
    devices.update(true, ms(start, 20), None, &notice);
    assert_eq!(number(&mut devices), Some(2));
    (book.borrow().wakes[1])();
    seat::enter(|_| {});
    let second = seat::enter(|ui| std::mem::take(&mut ui.slot::<Heard>().0));
    assert_eq!(second, vec![2]);
    for number in second {
        devices.removed(number);
    }
    devices.update(true, ms(start, 30), None, &notice);
    assert_eq!(number(&mut devices), Some(3));
}

#[test]
fn the_recovery_hooks_hear_once_of_new_devices_after_a_loss_and_never_of_a_plain_release() {
    let (mut devices, _, notice) = fake();
    devices.hooks.push(heard_none);
    let start = Instant::now();
    devices.update(true, start, None, &notice);
    assert!(devices.recovered().is_empty());
    devices.release();
    devices.update(true, ms(start, 10), None, &notice);
    assert!(devices.recovered().is_empty());
    devices.failed(DXGI_ERROR_DEVICE_REMOVED);
    devices.update(true, ms(start, 20), None, &notice);
    assert_eq!(devices.recovered().len(), 1);
    assert!(devices.recovered().is_empty());
    devices.trim_now();
}

fn heard_none(_: &mut Ui) {}

#[test]
fn a_dropped_generation_unregisters_from_the_device_then_the_wait_then_closes_the_event() {
    let (mut devices, book, notice) = fake();
    devices.update(true, Instant::now(), None, &notice);
    devices.release();
    assert_eq!(number(&mut devices), None);
    assert_eq!(book.borrow().calls, vec!["unregister device 1", "unregister wait 1", "close event 1"]);
}

#[test]
fn a_failing_windows_call_is_logged_not_unwrapped() {
    listen();
    let (mut devices, book, notice) = fake();
    {
        let mut book = book.borrow_mut();
        book.broken = true;
        book.fail_create = VecDeque::from([E_OUTOFMEMORY]);
    }
    let start = Instant::now();
    devices.update(true, start, None, &notice);
    assert_eq!(number(&mut devices), None);
    devices.update(true, ms(start, 250), None, &notice);
    assert_eq!(number(&mut devices), Some(1));
    assert_eq!(devices.failed(E_INVALIDARG), Health::Bug);
    devices.drew(ms(start, 250));
    devices.update(true, ms(start, 1_250), None, &notice);
    assert_eq!(number(&mut devices), Some(1));
    devices.release();
    assert_eq!(number(&mut devices), None);
    let lines = logged();
    for expected in ["could not be made", "could not be trimmed", "could not be ended", "could not be closed"] {
        assert!(lines.iter().any(|line| line.contains(expected)), "{expected} in {lines:?}");
    }
    devices.update(true, ms(start, 2_000), None, &notice);
    assert_eq!(number(&mut devices), Some(2));
}
