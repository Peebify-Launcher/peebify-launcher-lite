// ------------ Error Boundary ------------
// The page drawn in place of one whose data could not be built: the failure is written to the log with where it
// happened, then Try again, Back home (off Home) and Open logs folder. A second try within 10 s rebuilds the window.

use std::time::{Duration, Instant};

use peebify_ui::event::{Access, Event, Role};
use peebify_ui::look::{Align, Content, Dim, Direction, Edges, Position, Style};
use peebify_ui::scene::NodeId;
use peebify_ui::text::LineHeight;

use crate::views::app::Cx;
use crate::views::components::ui::controls::{ActionButton, ButtonProps};
use crate::views::components::ui::{flow, label, plain_text};
use crate::views::lib::i18n::t;
use crate::views::lib::ipc_games::open_logs_folder;
use crate::views::store::ui_store::View;
use crate::views::theme::{self, white};

const RETRY_WINDOW: Duration = Duration::from_secs(10);

#[derive(Default)]
struct LastRetry(Option<Instant>);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PageErrorOut {
    Retry,
    Reload,
    Home,
    Logs,
}

// Writes the page failure to the log with the page, active game and version, then flushes it.
pub fn report(cx: &mut Cx, view: View, error: &str) {
    let ui = &cx.stores.ui;
    let version = if ui.app_version.is_empty() { "unknown" } else { ui.app_version.as_str() };
    log::error!(
        "Page build failure (page {}): {error} (view {}, active game {}, version {version})",
        view.as_str(),
        view.as_str(),
        ui.active_game.as_str()
    );
    crate::backend::system::logger::flush();
}

// Tells whether the last try was less than ten seconds ago.
fn retried_lately(last: Option<Instant>, now: Instant) -> bool {
    last.is_some_and(|last| now.saturating_duration_since(last) < RETRY_WINDOW)
}

pub struct PageError {
    pub node: NodeId,
    retry: ActionButton,
    home: Option<ActionButton>,
    logs: ActionButton,
}

impl PageError {
    // Builds the error page with its message and Try again, Back home off Home, and Open logs folder.
    pub fn plant(cx: &mut Cx, parent: NodeId, view: View) -> PageError {
        let node = cx.scene().map_or(parent, |scene| {
            let node = scene.add(parent, Content::Group);
            let center = Style {
                position: Position::Absolute,
                inset: Edges::all(Dim::Px(0.0)),
                direction: Direction::Column,
                align: Align::Center,
                justify: Align::Center,
                gap: (0.0, 16.0),
                padding: Edges { top: 0.0, right: 24.0, bottom: 0.0, left: 24.0 },
                ..Style::default()
            };
            scene.set_style(node, center);
            let title = scene.add(node, plain_text());
            let mut heading = label(&t("crash.page.title"), theme::sans(18.0, 600), white(1.0));
            heading.line_height = LineHeight::Times(28.0 / 18.0);
            scene.set_content(title, Content::Text(heading));
            scene.set_style(title, flow());
            scene.set_access(title, Access::new(Role::Heading(2), &t("crash.page.title")));
            let mut body = label(&t("crash.page.body"), theme::sans(14.0, 400), white(0.6));
            (body.centered, body.wrap, body.line_height) = (true, Some(420.0), LineHeight::Times(20.0 / 14.0));
            let body = scene.add(node, Content::Text(body));
            scene.set_style(body, flow());
            node
        });
        let row = cx.scene().map_or(node, |scene| {
            let row = scene.add(node, Content::Group);
            scene.set_style(row, Style { direction: Direction::Row, align: Align::Center, gap: (8.0, 0.0), ..flow() });
            row
        });
        let button = |key: &str| ButtonProps { label: t(key), ..ButtonProps::default() };
        let retry = ActionButton::plant(cx, row, button("common.tryAgain"));
        let home = (view != View::Home).then(|| ActionButton::plant(cx, row, button("crash.page.backHome")));
        let logs = ActionButton::plant(cx, row, button("common.openLogsFolder"));
        PageError { node, retry, home, logs }
    }

    // Returns the button pressed, asking for a window rebuild when Try again comes twice within 10 s.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<PageErrorOut> {
        if self.retry.event(cx, event).is_some() {
            let last = cx.ui.slot::<LastRetry>();
            let reload = retried_lately(last.0, cx.now);
            last.0 = Some(cx.now);
            return Some(if reload { PageErrorOut::Reload } else { PageErrorOut::Retry });
        }
        if self.home.as_mut().and_then(|home| home.event(cx, event)).is_some() {
            return Some(PageErrorOut::Home);
        }
        if self.logs.event(cx, event).is_some() {
            open_logs_folder(cx);
            return Some(PageErrorOut::Logs);
        }
        None
    }
}

// ------------ Tests ------------
// A second try within ten seconds of the first rebuilds the window instead.

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_second_try_within_ten_seconds_reloads() {
        let now = Instant::now();
        assert!(!retried_lately(None, now));
        assert!(retried_lately(Some(now), now + Duration::from_secs(9)));
        assert!(!retried_lately(Some(now), now + Duration::from_secs(10)));
    }
}
