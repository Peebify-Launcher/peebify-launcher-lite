// ------------ Windows Tests ------------
// Real hidden windows on a real UI thread, named from this process's id and a tag: their answers, zoom and flushes.
// Also nested messages, closing, counters, data between processes, and the size a minimised window keeps.

use std::sync::atomic::AtomicBool;
use std::sync::{mpsc, Arc, Mutex};
use std::time::Instant;

use windows::Win32::Foundation::{LRESULT, POINT, SIZE};
use windows::Win32::UI::Input::Ime::{IMECHARPOSITION, IMR_QUERYCHARPOSITION};
use windows::Win32::UI::WindowsAndMessaging::{
    DefWindowProcW, GetClassNameW, GetWindowLongPtrW, IsWindow, PostMessageW, SendMessageW, SetWindowPos,
    GWL_EXSTYLE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOZORDER, WA_INACTIVE, WM_ACTIVATE, WM_CLOSE, WM_GETDPISCALEDSIZE,
    WM_IME_REQUEST, WM_NCACTIVATE, WM_SETFOCUS, WM_SIZE,
};

use super::*;
use crate::thread::{lock, seat};

const ROLE: &str = "PEEBIFY_UI_TEST_ROLE";
const PAYLOAD: &[u8] = b"C:\\somewhere|launcher.exe|--flag\0";

#[derive(Default)]
struct Sizes(u32);

fn sized(ui: &mut Ui, _: WindowId, message: &Message) {
    if message.id == WM_SIZE {
        ui.slot::<Sizes>().0 += 1;
    }
}

fn names(tag: &str) -> (String, String) {
    let stem = format!("peebify-ui-test-{}-{tag}", std::process::id());
    (format!("{stem}-sic"), format!("{stem}-siw"))
}

fn hidden(class: &str, answers: Answers) -> Spec<'_> {
    Spec {
        class,
        title: "",
        style: WS_POPUP.0,
        ex_style: (WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW).0,
        rect: Px { x: 0, y: 0, w: 120, h: 80 },
        answers,
    }
}

fn alive(hwnd: isize) -> bool {
    unsafe { IsWindow(Some(HWND(hwnd as _))) }.as_bool()
}

fn styles(hwnd: HWND) -> (isize, isize) {
    unsafe { (GetWindowLongPtrW(hwnd, GWL_STYLE), GetWindowLongPtrW(hwnd, GWL_EXSTYLE)) }
}

unsafe extern "system" fn plain(hwnd: HWND, id: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe { DefWindowProcW(hwnd, id, wparam, lparam) }
}

fn the_plugins_styles(class: &str, title: &str) -> (isize, isize) {
    let (class, title) = (wide(class), wide(title));
    unsafe {
        let instance = HINSTANCE(GetModuleHandleW(None).unwrap().0);
        let registered = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(plain),
            hInstance: instance,
            lpszClassName: PCWSTR(class.as_ptr()),
            ..Default::default()
        };
        RegisterClassExW(&registered);
        let hwnd = CreateWindowExW(
            WS_EX_NOACTIVATE | WS_EX_TRANSPARENT | WS_EX_LAYERED | WS_EX_TOOLWINDOW,
            PCWSTR(class.as_ptr()),
            PCWSTR(title.as_ptr()),
            WS_OVERLAPPED,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(instance),
            None,
        )
        .unwrap();
        SetWindowLongPtrW(hwnd, GWL_STYLE, (WS_VISIBLE | WS_POPUP).0 as isize);
        let read = styles(hwnd);
        DestroyWindow(hwnd).unwrap();
        read
    }
}

#[test]
fn a_window_that_keeps_its_scaled_size_answers_with_the_size_it_was_asked() {
    let running = seat::started();
    let (class, _) = names("keeps");
    let hwnd = seat::ask(&running, move |ui| {
        let answers = Answers { keep_scaled_size: true, ..Default::default() };
        let window = create(ui, &hidden(&class, answers), ignore).unwrap();
        hwnd(ui, window).unwrap()
    });
    let mut asked = SIZE { cx: 1920, cy: 1080 };
    let answered = unsafe {
        SendMessageW(
            HWND(hwnd as _),
            WM_GETDPISCALEDSIZE,
            Some(WPARAM(144)),
            Some(LPARAM(&mut asked as *mut SIZE as isize)),
        )
    };
    assert_eq!(answered.0, 1);
    assert_eq!((asked.cx, asked.cy), (1920, 1080));
    assert!(running.stop(Duration::from_secs(10)));
}

#[test]
fn the_zoom_scales_the_window_and_the_flush_leaves_the_character_boxes_it_answers_with() {
    let running = seat::started();
    let (class, _) = names("zoom");
    let (before, after, area, spot) = seat::ask(&running, move |ui| {
        let window = create(ui, &hidden(&class, Answers::default()), ignore).unwrap();
        let before = scale(ui, window);
        set_zoom(ui, window, 1.25);
        set_zoom(ui, window, f32::NAN);
        set_zoom(ui, window, 2.0);
        let after = scale(ui, window);
        let area = client(ui, window);
        set_char_boxes(ui, window, vec![Rect { x: 4.0, y: 6.0, w: 7.0, h: 16.0 }]);
        set_holes(ui, window, vec![Rect::default()]);
        set_caption(ui, window, vec![Rect::default()]);
        set_cursor(ui, window, Cursor::Text);
        let hwnd = HWND(hwnd(ui, window).unwrap() as _);
        let size = std::mem::size_of::<IMECHARPOSITION>() as u32;
        let mut asked = IMECHARPOSITION { dwSize: size, ..Default::default() };
        let lparam = LPARAM(&mut asked as *mut IMECHARPOSITION as isize);
        let wparam = WPARAM(IMR_QUERYCHARPOSITION as usize);
        let answered = unsafe { SendMessageW(hwnd, WM_IME_REQUEST, Some(wparam), Some(lparam)) };
        let mut corner = POINT::default();
        let _ = unsafe { windows::Win32::Graphics::Gdi::ClientToScreen(hwnd, &mut corner) };
        let spot = (answered.0, asked.pt.x - corner.x, asked.pt.y - corner.y, asked.cLineHeight);
        (before, after, area, spot)
    });
    assert_eq!(after, before * 2.0);
    assert!((area.w * after - 120.0).abs() < 0.01 && (area.h * after - 80.0).abs() < 0.01);
    let px = |css: f32| (css * after).round() as i32;
    assert_eq!(spot, (1, px(4.0), px(6.0), px(16.0) as u32));
    assert!(running.stop(Duration::from_secs(10)));
}

#[test]
fn a_message_nested_in_our_own_send_is_recorded_and_handled_once() {
    let running = seat::started();
    let (class, _) = names("nested");
    let window = seat::ask(&running, move |ui| create(ui, &hidden(&class, Answers::default()), sized).unwrap());
    let (before, inside, area) = seat::ask(&running, move |ui| {
        let hwnd = hwnd(ui, window).unwrap();
        let before = ui.slot::<Sizes>().0;
        let flags = SWP_NOACTIVATE | SWP_NOZORDER | SWP_NOMOVE;
        unsafe { SetWindowPos(HWND(hwnd as _), None, 0, 0, 300, 200, flags) }.unwrap();
        let scale = scale(ui, window);
        let area = client(ui, window);
        (before, ui.slot::<Sizes>().0, (area.w * scale, area.h * scale))
    });
    let after = seat::ask(&running, |ui| ui.slot::<Sizes>().0);
    assert_eq!(inside, before);
    assert_eq!(after, before + 1);
    assert!((area.0 - 300.0).abs() < 0.01 && (area.1 - 200.0).abs() < 0.01);
    assert!(running.stop(Duration::from_secs(10)));
}

#[test]
fn a_posted_close_message_leaves_a_hidden_window_alive() {
    let running = seat::started();
    let (class, _) = names("close");
    let (window, hwnd) = seat::ask(&running, move |ui| {
        let window = create(ui, &hidden(&class, Answers::default()), ignore).unwrap();
        (window, hwnd(ui, window).unwrap())
    });
    unsafe { PostMessageW(Some(HWND(hwnd as _)), WM_CLOSE, WPARAM(0), LPARAM(0)) }.unwrap();
    unsafe { SendMessageW(HWND(hwnd as _), WM_CLOSE, None, None) };
    seat::ask(&running, |_| ());
    assert!(alive(hwnd));
    seat::ask(&running, move |ui| {
        destroy(ui, window);
        assert!(super::hwnd(ui, window).is_none());
    });
    seat::settled(&running);
    assert!(!alive(hwnd));
    assert!(running.stop(Duration::from_secs(10)));
}

#[test]
fn activation_messages_are_counted_per_window_while_a_turn_runs() {
    let running = seat::started();
    let (class, _) = names("counted");
    let (first, second) = seat::ask(&running, move |ui| {
        let first = create(ui, &hidden(&class, Answers::default()), ignore).unwrap();
        let second = create(ui, &hidden(&class, Answers::default()), ignore).unwrap();
        let before = (activations(ui, first), activations(ui, second));
        let one = HWND(hwnd(ui, first).unwrap() as _);
        let two = HWND(hwnd(ui, second).unwrap() as _);
        unsafe {
            SendMessageW(one, WM_ACTIVATE, Some(WPARAM(WA_INACTIVE as usize)), None);
            SendMessageW(one, WM_ACTIVATE, Some(WPARAM(WA_INACTIVE as usize)), None);
            SendMessageW(one, WM_SETFOCUS, None, None);
            SendMessageW(two, WM_NCACTIVATE, Some(WPARAM(0)), None);
        }
        assert_eq!(before, (Activations::default(), Activations::default()));
        (activations(ui, first), activations(ui, second))
    });
    assert_eq!(first, Activations { activate: 2, focus: 1, nc_activate: 0 });
    assert_eq!(second, Activations { activate: 0, focus: 0, nc_activate: 1 });
    assert!(running.stop(Duration::from_secs(10)));
}

#[test]
fn the_listening_window_has_the_plugins_class_name_and_styles() {
    let running = seat::started();
    let (class, title) = names("styles");
    let (listening, reference) = (names("styles"), names("styles-reference"));
    let expected = seat::ask(&running, move |ui| {
        assert!(listen(ui, &listening.0, &listening.1, |_, _| {}));
        the_plugins_styles(&reference.0, &reference.1)
    });
    let (wide_class, wide_title) = (wide(&class), wide(&title));
    let found = unsafe { FindWindowW(PCWSTR(wide_class.as_ptr()), PCWSTR(wide_title.as_ptr())) }.unwrap();
    let mut name = [0u16; 256];
    let length = unsafe { GetClassNameW(found, &mut name) } as usize;
    assert_eq!(String::from_utf16_lossy(&name[..length]), class);
    assert_eq!(styles(found), expected);
    let style = styles(found).0 as u32;
    assert_eq!(style & (WS_VISIBLE | WS_POPUP).0, (WS_VISIBLE | WS_POPUP).0);
    let wanted = (WS_EX_NOACTIVATE | WS_EX_TRANSPARENT | WS_EX_LAYERED | WS_EX_TOOLWINDOW).0;
    assert_eq!(styles(found).1 as u32 & wanted, wanted);
    assert!(running.stop(Duration::from_secs(10)));
    assert!(unsafe { FindWindowW(PCWSTR(wide_class.as_ptr()), PCWSTR(wide_title.as_ptr())) }.is_err());
}

#[test]
fn a_second_process_reaches_the_first_through_the_same_names() {
    if let Ok(role) = std::env::var(ROLE) {
        let (class, title) = role.split_once('|').unwrap();
        let sent = send_data(class, title, 1542, PAYLOAD, 40, Duration::from_millis(25), Duration::from_secs(10));
        assert_eq!(sent, Sent::Delivered);
        return;
    }
    let running = seat::started();
    let (class, title) = names("second");
    let got = Arc::new(Mutex::new(Vec::new()));
    let (listening, kept) = ((class.clone(), title.clone()), got.clone());
    assert!(seat::ask(&running, move |ui| {
        listen(ui, &listening.0, &listening.1, move |kind, bytes| lock(&kept).push((kind, bytes.to_vec())))
    }));
    let second = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "window::tests::a_second_process_reaches_the_first_through_the_same_names"])
        .env(ROLE, format!("{class}|{title}"))
        .output()
        .unwrap();
    assert!(second.status.success());
    assert_eq!(*lock(&got), vec![(1542usize, PAYLOAD.to_vec())]);
    assert!(running.stop(Duration::from_secs(10)));
}

#[test]
fn the_sender_waits_until_the_receiver_has_handled_the_message() {
    let running = seat::started();
    let (class, title) = names("waits");
    let handled = Arc::new(AtomicBool::new(false));
    let (listening, flag) = ((class.clone(), title.clone()), handled.clone());
    assert!(seat::ask(&running, move |ui| {
        listen(ui, &listening.0, &listening.1, move |_, _| {
            std::thread::sleep(Duration::from_millis(300));
            flag.store(true, Ordering::SeqCst);
        })
    }));
    let asked = Instant::now();
    let sent = send_data(&class, &title, 1542, PAYLOAD, 1, Duration::ZERO, Duration::from_secs(10));
    assert_eq!(sent, Sent::Delivered);
    assert!(handled.load(Ordering::SeqCst));
    assert!(asked.elapsed() >= Duration::from_millis(250));
    assert!(running.stop(Duration::from_secs(10)));
}

#[test]
fn a_sender_waits_for_a_window_that_appears_late() {
    let running = seat::started();
    let (class, title) = names("late");
    let looking = (class.clone(), title.clone());
    let sender = std::thread::spawn(move || {
        send_data(&looking.0, &looking.1, 7, b"late", 40, Duration::from_millis(25), Duration::from_secs(10))
    });
    std::thread::sleep(Duration::from_millis(200));
    assert!(!sender.is_finished());
    assert!(seat::ask(&running, move |ui| listen(ui, &class, &title, |_, _| {})));
    assert_eq!(sender.join().unwrap(), Sent::Delivered);
    assert!(running.stop(Duration::from_secs(10)));
}

#[test]
fn a_sender_gives_up_when_nobody_answers() {
    let (class, title) = names("silent");
    let asked = Instant::now();
    let sent = send_data(&class, &title, 1, b"", 3, Duration::from_millis(20), Duration::from_secs(1));
    assert_eq!(sent, Sent::NotFound);
    assert!(asked.elapsed() >= Duration::from_millis(30));

    let running = seat::started();
    let listening = (class.clone(), title.clone());
    assert!(seat::ask(&running, move |ui| listen(ui, &listening.0, &listening.1, |_, _| {})));
    let (release, held) = mpsc::channel::<()>();
    let (entered, wedged) = mpsc::channel::<()>();
    running.poster().post(move |_| {
        entered.send(()).unwrap();
        let _ = held.recv();
    });
    wedged.recv_timeout(Duration::from_secs(10)).unwrap();
    let sent = send_data(&class, &title, 1, b"", 1, Duration::ZERO, Duration::from_millis(200));
    assert_eq!(sent, Sent::TimedOut);
    release.send(()).unwrap();
    assert!(running.stop(Duration::from_secs(10)));
}

#[test]
fn a_minimised_window_keeps_the_last_size_it_really_had() {
    let kept = Cell::new((0, 0));
    assert_eq!(kept_size(&kept, (0, 0), true), (0, 0));
    assert_eq!(kept_size(&kept, (1280, 720), false), (1280, 720));
    assert_eq!(kept_size(&kept, (0, 0), true), (1280, 720));
    assert_eq!(kept_size(&kept, (160, 0), true), (1280, 720));
    assert_eq!(kept_size(&kept, (0, 0), false), (0, 0));
    assert_eq!(kept_size(&kept, (1600, 900), false), (1600, 900));
    assert_eq!(kept_size(&kept, (0, 0), true), (1600, 900));
}
