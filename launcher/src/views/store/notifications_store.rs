// ------------ Notifications ------------
// The notification list and toasts, and the icon and colors each notification type is drawn with. The main window and
// the drawer each keep one.

use std::rc::Rc;

use peebify_ui::Color;

use crate::views::app::{Cx, Screens};
use crate::views::lib::icons;

// ------------ Notification Store ------------
// The notification list and the short lived toasts. Repeated errors in a row are collapsed so they don't flood the
// screen. Every rule takes the time it runs at, in milliseconds since the epoch.

const ERROR_DEDUPE_MS: f64 = 5000.0;
const MAX_ITEMS: usize = 50;
const MAX_TOASTS: usize = 4;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum NotifType {
    #[default]
    Info,
    Progress,
    Success,
    Warning,
    Error,
}

pub type Run = Rc<dyn Fn(&mut Cx<'_>, &mut Screens)>;

#[derive(Clone)]
pub struct NotifAction {
    pub label: String,
    pub run: Run,
}

#[derive(Clone)]
pub struct Notification {
    pub id: u64,
    pub kind: NotifType,
    pub title: String,
    pub text: String,
    pub time: f64,
    pub read: bool,
    pub action: Option<NotifAction>,
    pub key: Option<String>,
}

#[derive(Clone)]
pub struct Notice {
    pub kind: NotifType,
    pub title: String,
    pub text: String,
    pub action: Option<NotifAction>,
    pub key: Option<String>,
}

impl Notice {
    // Makes a notice of the given type with no action and no key.
    pub fn new(kind: NotifType, title: String, text: String) -> Notice {
        Notice { kind, title, text, action: None, key: None }
    }

    // Sets the key that lets repeated errors of one source fold together.
    pub fn key(mut self, key: Option<String>) -> Notice {
        self.key = key;
        self
    }

    // Adds a button with this label that runs the given action.
    pub fn action(mut self, label: String, run: Run) -> Notice {
        self.action = Some(NotifAction { label, run });
        self
    }
}

// Builds the notification key for a game's failed download job.
pub fn job_failure_key(game_id: &str) -> String {
    format!("job-failure:{game_id}")
}

#[derive(Default)]
pub struct Notifications {
    pub items: Vec<Notification>,
    pub toasts: Vec<Notification>,
    pub open: bool,
    made: u64,
}

impl Notifications {
    // Hands out the next notification id, never reused.
    fn next_id(&mut self) -> u64 {
        self.made += 1;
        self.made
    }

    // Adds a toast and drops the oldest ones past the toast limit.
    fn add_toast(&mut self, item: Notification) {
        self.toasts.push(item);
        let over = self.toasts.len().saturating_sub(MAX_TOASTS);
        self.toasts.drain(..over);
    }

    // Adds a notice to the list, with a toast while the panel is closed, skipping repeated errors.
    pub fn push(&mut self, notice: Notice, now_ms: f64) {
        let repeated = |item: &Notification| {
            item.kind == NotifType::Error
                && (item.text == notice.text || (notice.key.is_some() && item.key == notice.key))
                && now_ms - item.time < ERROR_DEDUPE_MS
        };
        if notice.kind == NotifType::Error && self.items.iter().any(repeated) {
            return;
        }
        let item = Notification {
            id: self.next_id(),
            kind: notice.kind,
            title: notice.title,
            text: notice.text,
            time: now_ms,
            read: self.open,
            action: notice.action,
            key: notice.key,
        };
        if !self.open {
            self.add_toast(item.clone());
        }
        self.items.insert(0, item);
        self.items.truncate(MAX_ITEMS);
    }

    // Shows a toast only, never kept in the list, and nothing while the panel is open.
    pub fn toast(&mut self, notice: Notice, now_ms: f64) {
        if self.open {
            return;
        }
        let item = Notification {
            id: self.next_id(),
            kind: notice.kind,
            title: notice.title,
            text: notice.text,
            time: now_ms,
            read: true,
            action: notice.action,
            key: None,
        };
        self.add_toast(item);
    }

    // Removes a notification from the list and from the toasts.
    pub fn dismiss(&mut self, id: u64) {
        self.items.retain(|item| item.id != id);
        self.toasts.retain(|item| item.id != id);
    }

    // Removes a toast while keeping its notification in the list.
    pub fn dismiss_toast(&mut self, id: u64) {
        self.toasts.retain(|item| item.id != id);
    }

    // Empties the notification list and the toasts.
    pub fn clear_all(&mut self) {
        self.items.clear();
        self.toasts.clear();
    }

    // Opens the panel when closed and closes it when open.
    pub fn toggle_panel(&mut self) {
        let open = !self.open;
        self.set_open(open);
    }

    // Opens or closes the panel, and opening marks every notification read and clears the toasts.
    pub fn set_open(&mut self, open: bool) {
        self.open = open;
        if open {
            for item in &mut self.items {
                item.read = true;
            }
            self.toasts.clear();
        }
    }
}

// ------------ Notification Icons ------------
// Blue for information, violet for work under way, green when done, amber when it needs a look, red when it failed,
// each with its own icon so the color is never the only difference; `tint` and `edge` color an unread panel row.

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NotifColors {
    pub bg: Color,
    pub fg: Color,
    pub tint: Color,
    pub edge: Color,
}

// Builds a color from red, green, blue and an opacity.
const fn rgba(r: u8, g: u8, b: u8, a: f32) -> Color {
    Color { r, g, b, a }
}

// Builds an opaque color from a hex value like 0x93c5fd.
const fn hex(value: u32) -> Color {
    rgba((value >> 16) as u8, (value >> 8) as u8, value as u8, 1.0)
}

// Builds a type's badge, icon, row tint and edge colors from one base color.
const fn colors(r: u8, g: u8, b: u8, fg: u32, edge: f32) -> NotifColors {
    NotifColors { bg: rgba(r, g, b, 0.18), fg: hex(fg), tint: rgba(r, g, b, 0.07), edge: rgba(r, g, b, edge) }
}

// Returns the icon drawn for a notification type.
pub fn notif_icon(kind: NotifType) -> &'static [&'static str] {
    match kind {
        NotifType::Info => icons::INFO,
        NotifType::Progress => icons::ACTIVITY,
        NotifType::Success => icons::CHECK_CIRCLE_2,
        NotifType::Warning => icons::ALERT_TRIANGLE,
        NotifType::Error => icons::X_CIRCLE,
    }
}

// Returns the badge, icon, row tint and edge colors of a notification type.
pub const fn notif_icon_colors(kind: NotifType) -> NotifColors {
    match kind {
        NotifType::Info => colors(96, 165, 250, 0x93c5fd, 0.2),
        NotifType::Progress => colors(167, 139, 250, 0xc4b5fd, 0.2),
        NotifType::Success => colors(52, 211, 153, 0x6ee7b7, 0.2),
        NotifType::Warning => colors(250, 204, 21, 0xfcd34d, 0.2),
        NotifType::Error => colors(239, 68, 68, 0xfca5a5, 0.22),
    }
}

// ------------ Tests ------------
// Repeated errors folded within five seconds, the list and toast caps, and opening the panel marking things read,
// against a fixed clock.

#[cfg(test)]
mod tests {
    use super::*;

    const START: f64 = 1_773_565_200_000.0;

    fn note(kind: NotifType, title: &str, text: &str) -> Notice {
        Notice::new(kind, title.to_string(), text.to_string())
    }

    fn error(title: &str, text: &str) -> Notice {
        note(NotifType::Error, title, text)
    }

    fn info(title: &str, text: &str) -> Notice {
        note(NotifType::Info, title, text)
    }

    fn texts(list: &[Notification]) -> Vec<&str> {
        list.iter().map(|item| item.text.as_str()).collect()
    }

    #[test]
    fn keeps_one_error_when_the_same_text_comes_again_within_5_seconds() {
        let mut store = Notifications::default();
        store.push(error("Download failed", "Disk full."), START);
        store.push(error("Download failed", "Disk full."), START + 4999.0);
        assert_eq!(store.items.len(), 1);
        assert_eq!(store.toasts.len(), 1);
    }

    #[test]
    fn shows_the_same_error_again_once_5_seconds_have_passed() {
        let mut store = Notifications::default();
        store.push(error("Download failed", "Disk full."), START);
        store.push(error("Download failed", "Disk full."), START + 5000.0);
        assert_eq!(store.items.len(), 2);
    }

    #[test]
    fn folds_errors_that_share_a_key_even_when_their_text_differs() {
        let mut store = Notifications::default();
        let keyed = |text: &str, key: &str| error("Update failed", text).key(Some(key.to_string()));
        store.push(keyed("Disk full.", "job-failure:wuwa"), START);
        store.push(keyed("Offline.", "job-failure:wuwa"), START);
        store.push(keyed("Offline.", "job-failure:zzz"), START);
        let keys: Vec<Option<&str>> = store.items.iter().map(|item| item.key.as_deref()).collect();
        assert_eq!(keys, [Some("job-failure:zzz"), Some("job-failure:wuwa")]);
    }

    #[test]
    fn keeps_different_errors_and_repeated_notices_of_other_types() {
        let mut store = Notifications::default();
        store.push(error("Failed", "Disk full."), START);
        store.push(error("Failed", "Offline."), START);
        store.push(note(NotifType::Warning, "Heads up", "Disk full."), START);
        store.push(note(NotifType::Warning, "Heads up", "Disk full."), START);
        store.push(info("Info", "Same."), START);
        store.push(info("Info", "Same."), START);
        assert_eq!(store.items.len(), 6);
    }

    #[test]
    fn keeps_the_newest_50_notifications_newest_first() {
        let mut store = Notifications::default();
        for i in 0..60 {
            store.push(info("Note", &format!("n{i}")), START);
        }
        assert_eq!(store.items.len(), 50);
        assert_eq!(store.items[0].text, "n59");
        assert_eq!(store.items[49].text, "n10");
    }

    #[test]
    fn shows_at_most_4_toasts_the_newest_ones() {
        let mut store = Notifications::default();
        for i in 0..6 {
            store.push(info("Note", &format!("n{i}")), START);
        }
        assert_eq!(texts(&store.toasts), ["n2", "n3", "n4", "n5"]);
        store.toast(info("Toast", "t0"), START);
        assert_eq!(texts(&store.toasts), ["n3", "n4", "n5", "t0"]);
        assert_eq!(store.items.len(), 6);
    }

    #[test]
    fn marks_every_notification_read_and_clears_the_toasts_when_opened() {
        let mut store = Notifications::default();
        store.push(info("One", "a"), START);
        store.push(error("Two", "b"), START);
        assert!(store.items.iter().all(|item| !item.read));
        store.toggle_panel();
        assert!(store.open);
        assert!(store.items.iter().all(|item| item.read));
        assert!(store.toasts.is_empty());
    }

    #[test]
    fn marks_them_read_through_set_open_too_and_leaves_them_when_closed() {
        let mut store = Notifications::default();
        store.push(info("One", "a"), START);
        store.set_open(false);
        assert!(!store.items[0].read);
        assert_eq!(store.toasts.len(), 1);
        store.set_open(true);
        assert!(store.items[0].read);
        assert!(store.toasts.is_empty());
    }

    #[test]
    fn files_new_notifications_as_read_with_no_toast_while_it_is_open() {
        let mut store = Notifications::default();
        store.set_open(true);
        store.push(info("One", "a"), START);
        store.toast(info("Toast", "t"), START);
        assert_eq!(store.items.len(), 1);
        assert!(store.items[0].read);
        assert!(store.toasts.is_empty());
    }

    #[test]
    fn keeps_the_read_marks_when_closed_again() {
        let mut store = Notifications::default();
        store.push(info("One", "a"), START);
        store.toggle_panel();
        store.toggle_panel();
        assert!(!store.open);
        assert!(store.items[0].read);
    }

    #[test]
    fn dismissing_removes_from_the_list_and_the_toasts_and_ids_stay_apart() {
        let mut store = Notifications::default();
        store.push(info("One", "a"), START);
        store.push(info("Two", "b"), START);
        assert_ne!(store.items[0].id, store.items[1].id);
        let first = store.items[1].id;
        store.dismiss_toast(first);
        assert_eq!(texts(&store.toasts), ["b"]);
        assert_eq!(store.items.len(), 2);
        store.dismiss(first);
        assert_eq!(texts(&store.items), ["b"]);
        store.clear_all();
        assert!(store.items.is_empty() && store.toasts.is_empty());
        assert_eq!(job_failure_key("wuwa"), "job-failure:wuwa");
    }

    #[test]
    fn each_type_has_its_own_icon_and_the_web_colors() {
        let kinds = [NotifType::Info, NotifType::Progress, NotifType::Success, NotifType::Warning, NotifType::Error];
        for (at, kind) in kinds.iter().enumerate() {
            for other in &kinds[at + 1..] {
                assert_ne!(notif_icon(*kind), notif_icon(*other));
            }
        }
        let info = notif_icon_colors(NotifType::Info);
        assert_eq!(info.bg, Color { r: 96, g: 165, b: 250, a: 0.18 });
        assert_eq!(info.fg, Color { r: 0x93, g: 0xc5, b: 0xfd, a: 1.0 });
        assert_eq!(info.edge.a, 0.2);
        let error = notif_icon_colors(NotifType::Error);
        assert_eq!((error.tint, error.edge.a), (Color { r: 239, g: 68, b: 68, a: 0.07 }, 0.22));
    }
}
