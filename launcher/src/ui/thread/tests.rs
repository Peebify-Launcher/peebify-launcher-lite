// ------------ UI Thread Tests ------------
// The turn's rules through the fake mailbox, then a real thread and mailbox for the stop, the window kind and load.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::atomic::AtomicUsize;
use std::sync::mpsc;

use windows::core::BOOL;
use windows::Win32::UI::WindowsAndMessaging::{EnumWindows, IsWindow};

use super::seat::TimerCall;
use super::*;

#[derive(Default)]
struct Seen(Vec<u32>);

#[derive(Default)]
struct Count(u32);

fn note(ui: &mut Ui, message: &Message) {
    ui.slot::<Seen>().0.push(message.id);
}

fn count(ui: &mut Ui) {
    ui.slot::<Count>().0 += 1;
}

fn other(id: u32) -> Message {
    Message { hwnd: 77, id, wparam: 0, lparam: 0, payload: None }
}

#[test]
fn posts_from_several_threads_arrive_in_each_threads_order() {
    let poster = Poster(Arc::new(Shared::default()));
    seat::take_for(&poster);
    let arrived = Arc::new(Mutex::new(Vec::new()));
    let posting: Vec<_> = (0..4u32)
        .map(|thread| {
            let (poster, arrived) = (poster.clone(), arrived.clone());
            std::thread::spawn(move || {
                for step in 0..500u32 {
                    let arrived = arrived.clone();
                    poster.post(move |_| lock(&arrived).push((thread, step)));
                }
            })
        })
        .collect();
    for thread in posting {
        thread.join().unwrap();
    }
    seat::enter(|_| {});
    let arrived = lock(&arrived);
    assert_eq!(arrived.len(), 2000);
    for thread in 0..4u32 {
        let steps: Vec<u32> = arrived.iter().filter(|(from, _)| *from == thread).map(|(_, step)| *step).collect();
        assert_eq!(steps, (0..500).collect::<Vec<u32>>());
    }
}

#[test]
fn a_post_never_blocks_the_posting_thread() {
    seat::take();
    let ran = Arc::new(AtomicUsize::new(0));
    let counted = ran.clone();
    seat::enter(move |ui| {
        let poster = ui.poster();
        let posting = std::thread::spawn(move || {
            for _ in 0..1000 {
                let counted = counted.clone();
                poster.post(move |_| {
                    counted.fetch_add(1, Ordering::SeqCst);
                });
            }
        });
        posting.join().unwrap();
    });
    assert_eq!(ran.load(Ordering::SeqCst), 1000);
}

#[test]
fn a_post_made_before_the_thread_is_up_is_handled_when_it_comes_up() {
    let poster = Poster(Arc::new(Shared::default()));
    let ran = Arc::new(AtomicBool::new(false));
    let flag = ran.clone();
    poster.post(move |_| flag.store(true, Ordering::SeqCst));
    assert!(!ran.load(Ordering::SeqCst));
    seat::take_for(&poster);
    turn();
    assert!(ran.load(Ordering::SeqCst));
}

#[test]
fn a_message_recorded_inside_a_job_is_handled_by_the_same_turn_not_dropped() {
    seat::take();
    seat::enter(|ui| ui.on_message(note));
    let before = seat::enter(|ui| ui.counters());
    seat::enter(|ui| {
        ui.poster().post(|ui| {
            record(other(5));
            assert!(ui.slot::<Seen>().0.is_empty());
        });
    });
    let after = seat::enter(|ui| ui.counters());
    assert_eq!(seat::enter(|ui| std::mem::take(&mut ui.slot::<Seen>().0)), vec![5]);
    assert_eq!(after.messages - before.messages, 1);
    assert_eq!(after.turns - before.turns, 2);
}

#[test]
fn a_message_recorded_while_no_turn_runs_starts_one() {
    seat::take();
    seat::enter(|ui| ui.on_message(note));
    let before = seat::enter(|ui| ui.counters());
    record(other(9));
    let after = seat::enter(|ui| ui.counters());
    assert_eq!(seat::enter(|ui| std::mem::take(&mut ui.slot::<Seen>().0)), vec![9]);
    assert_eq!(after.turns - before.turns, 2);
    assert_eq!(after.messages - before.messages, 1);
}

#[test]
fn the_turn_end_hooks_run_once_however_many_marks_were_set() {
    seat::take();
    seat::enter(|ui| {
        ui.at_turn_end(count);
        ui.at_turn_end(count);
        let poster = ui.poster();
        for _ in 0..3 {
            poster.post(|ui| {
                ui.mark();
                ui.mark();
            });
        }
    });
    assert_eq!(seat::enter(|ui| ui.slot::<Count>().0), 1);
    seat::enter(|_| {});
    assert_eq!(seat::enter(|ui| ui.slot::<Count>().0), 1);
}

fn count_and_ask_again(ui: &mut Ui) {
    ui.slot::<Count>().0 += 1;
    ui.poster().post(|ui| ui.mark());
}

#[test]
fn a_turn_that_never_settles_hands_windows_a_turn_and_goes_on_from_a_timer() {
    let timers = seat::take();
    seat::enter(|ui| {
        ui.at_turn_end(count_and_ask_again);
        ui.mark();
    });
    assert_eq!(seat::enter(|ui| ui.slot::<Count>().0), MOST_PASSES);
    let set: Vec<u32> = timers
        .borrow()
        .iter()
        .filter_map(|call| match call {
            TimerCall::Set(id, 0) => Some(*id),
            _ => None,
        })
        .collect();
    assert_eq!(set.len(), 2, "each stopped turn sets one timer");
    seat::timer_arrives(set[1]);
    assert_eq!(seat::enter(|ui| ui.slot::<Count>().0), 3 * MOST_PASSES);
}

#[test]
fn an_effect_runs_with_nothing_borrowed_and_its_result_reaches_the_follow_up() {
    seat::take();
    let handled_inside = Rc::new(Cell::new(false));
    let inside = handled_inside.clone();
    seat::enter(move |ui| {
        ui.on_message(note);
        ui.effect(
            move || {
                record(other(3));
                let handled = leave_home().map(|mut ui| {
                    let handled = ui.slot::<Seen>().0 == vec![3];
                    come_home(ui);
                    handled
                });
                inside.set(handled == Some(true));
                42u32
            },
            |ui, returned| ui.slot::<Count>().0 = returned,
        );
    });
    assert!(handled_inside.get());
    assert_eq!(seat::enter(|ui| ui.slot::<Count>().0), 42);
}

#[test]
fn a_turn_started_inside_a_modal_effect_runs_jobs() {
    seat::take();
    let ran_inside = Rc::new(Cell::new(false));
    let inside = ran_inside.clone();
    seat::enter(move |ui| {
        let poster = ui.poster();
        ui.effect(
            move || {
                let ran = Arc::new(AtomicBool::new(false));
                let flag = ran.clone();
                poster.post(move |_| flag.store(true, Ordering::SeqCst));
                record(Message { hwnd: seat::MAILBOX, id: JOBS_WAITING, wparam: 0, lparam: 0, payload: None });
                inside.set(ran.load(Ordering::SeqCst));
            },
            |_, ()| {},
        );
    });
    assert!(ran_inside.get());
}

#[test]
fn a_slot_is_made_once_and_kept() {
    seat::take();
    seat::enter(|ui| {
        assert_eq!(ui.slot::<Count>().0, 0);
        ui.slot::<Count>().0 = 7;
        ui.slot::<Seen>().0.push(1);
    });
    seat::enter(|ui| {
        assert_eq!(ui.slot::<Count>().0, 7);
        assert_eq!(ui.slot::<Seen>().0, vec![1]);
    });
}

#[test]
fn a_delay_fires_once_and_the_layer_never_starts_a_periodic_timer() {
    let calls = seat::take();
    let (kept, dropped) = seat::enter(|ui| {
        let kept = ui.after(Duration::from_millis(160), count);
        let dropped = ui.after(Duration::from_millis(2200), count);
        ui.cancel(dropped);
        (kept, dropped)
    });
    assert_eq!(
        *calls.borrow(),
        vec![TimerCall::Set(kept.0, 160), TimerCall::Set(dropped.0, 2200), TimerCall::Kill(dropped.0)]
    );
    seat::timer_arrives(dropped.0);
    assert_eq!(seat::enter(|ui| ui.slot::<Count>().0), 0);
    seat::timer_arrives(kept.0);
    seat::timer_arrives(kept.0);
    assert_eq!(seat::enter(|ui| ui.slot::<Count>().0), 1);
    let calls = calls.borrow();
    for call in calls.iter() {
        if let TimerCall::Set(id, _) = call {
            assert!(calls.contains(&TimerCall::Kill(*id)));
        }
    }
}

#[test]
fn a_function_that_windows_lacks_is_reported_missing_not_called() {
    assert!(find_function("user32.dll", "PostMessageW").is_some());
    assert!(find_function("user32.dll", "PeebifyHasNoSuchFunction").is_none());
    assert!(find_function("peebify-has-no-such-library.dll", "PostMessageW").is_none());
}

#[test]
fn stop_returns_within_its_bound_when_the_thread_is_wedged() {
    let running = seat::started();
    let (release, held) = mpsc::channel::<()>();
    let (entered, wedged) = mpsc::channel::<()>();
    running.poster().post(move |_| {
        entered.send(()).unwrap();
        let _ = held.recv();
    });
    wedged.recv_timeout(Duration::from_secs(10)).unwrap();
    let asked = Instant::now();
    assert!(!running.stop(Duration::from_millis(200)));
    assert!(asked.elapsed() >= Duration::from_millis(150));
    assert!(asked.elapsed() < Duration::from_secs(5));
    release.send(()).unwrap();
    assert!(running.stop(Duration::from_secs(10)));
    let late = Arc::new(AtomicBool::new(false));
    let flag = late.clone();
    running.poster().post(move |_| flag.store(true, Ordering::SeqCst));
    assert!(lock(&running.poster.0.jobs).is_empty());
    assert!(!late.load(Ordering::SeqCst));
}

unsafe extern "system" fn collect(hwnd: HWND, found: LPARAM) -> BOOL {
    unsafe { (*(found.0 as *mut Vec<isize>)).push(hwnd.0 as isize) };
    BOOL(1)
}

#[test]
fn the_mailbox_is_not_found_by_enum_windows() {
    let running = seat::started();
    let mailbox = running.poster.0.mailbox.load(Ordering::SeqCst);
    assert!(unsafe { IsWindow(Some(HWND(mailbox as _))) }.as_bool());
    let mut found: Vec<isize> = Vec::new();
    unsafe { EnumWindows(Some(collect), LPARAM(&mut found as *mut Vec<isize> as isize)) }.unwrap();
    assert!(!found.is_empty());
    assert!(!found.contains(&mailbox));
    assert!(running.stop(Duration::from_secs(10)));
}

#[test]
fn ten_thousand_posts_from_four_threads_all_arrive() {
    let running = seat::started();
    let arrived = Arc::new(AtomicUsize::new(0));
    let posting: Vec<_> = (0..4)
        .map(|_| {
            let (poster, arrived) = (running.poster().clone(), arrived.clone());
            std::thread::spawn(move || {
                for _ in 0..2500 {
                    let arrived = arrived.clone();
                    poster.post(move |_| {
                        arrived.fetch_add(1, Ordering::SeqCst);
                    });
                }
            })
        })
        .collect();
    for thread in posting {
        thread.join().unwrap();
    }
    seat::ask(&running, |_| ());
    assert_eq!(arrived.load(Ordering::SeqCst), 10_000);
    assert!(running.stop(Duration::from_secs(10)));
}
