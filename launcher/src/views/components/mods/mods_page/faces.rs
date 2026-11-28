// ------------ The Faces ------------
// Off: the opt-in panel, then the frame rate unlock. On: the picker, the mod support box, the frame rate unlock, then
// the view switch while the game supports mods.

use peebify_ui::event::Event;
use peebify_ui::scene::NodeId;

use super::super::fps_unlock_section::FpsUnlockSection;
use super::super::mods_opt_in::{ModsOptIn, OptInGame, OptInOut};
use crate::views::app::Cx;
use crate::views::components::dialogs::game_picker_grid::{GamePickerGrid, GamePickerProps};
use crate::views::components::settings::setting_row::SettingRow;
use crate::views::components::ui::controls::ToggleProps;
use crate::views::components::ui::panels::{BoxProps, CardProps, GroupBox, GroupLabel, LabelProps, SettingCard};
use crate::views::components::ui::flow;
use crate::views::data::games::GameId;
use crate::views::data::settings::mods_settings;
use crate::views::lib::i18n::t;
use crate::views::lib::icons::ALERT_TRIANGLE;
use crate::views::lib::ipc_mods::{ModSupportedGame, ModsStatus};
use crate::views::store::mods_store::MOD_RISK_WARNING;
use crate::views::store::Changed;
use super::setup::{switch, unsupported_props, Setup, Switch, Tools};
use super::{column, icon, picker_subtitle, Ask, BrowseSeed, FaceKind, Facts, ViewSwitch};

pub(super) struct ModsFace {
    node: NodeId,
    grid: GamePickerGrid,
    heading: GroupLabel,
    master: Switch,
    rows: Vec<SettingRow>,
    setup_slot: NodeId,
    setup: Option<Setup>,
    fps_slot: NodeId,
    fps: Option<FpsUnlockSection>,
    view_slot: NodeId,
    view: Option<ViewSwitch>,
}

pub(super) enum Face {
    OptIn(ModsOptIn),
    Mods(Box<ModsFace>),
}

// Returns the game picker props, limited to games with mod support and their status lines.
pub(super) fn picker_props(facts: &Facts) -> GamePickerProps {
    let capable: Vec<GameId> =
        facts.status.supported_games.iter().filter_map(|row| row.id.parse::<GameId>().ok()).collect();
    let ids = (!capable.is_empty()).then_some(capable);
    let shown = ids.clone().unwrap_or_else(|| GameId::ALL.to_vec());
    let subtitle_for = shown.into_iter().map(|id| (id, picker_subtitle(&facts.status, id))).collect();
    GamePickerProps { ids, subtitle_for }
}

// Returns the mod-capable games with their loaders for the opt-in panel.
pub(super) fn opt_in_games(status: &ModsStatus) -> Vec<OptInGame> {
    let row = |found: &ModSupportedGame| {
        found.id.parse::<GameId>().ok().map(|id| OptInGame { id, variant: found.variant.clone() })
    };
    status.supported_games.iter().filter_map(row).collect()
}

// Returns the mod support switch's card and toggle, with the risk warning as its description.
fn master_props(facts: &Facts) -> (CardProps, ToggleProps) {
    let title = t("settings.mods.enableModSupport");
    let card = CardProps {
        title: title.clone(),
        description: Some(t(MOD_RISK_WARNING)),
        icon: icon(ALERT_TRIANGLE),
        ..CardProps::default()
    };
    (card, switch(facts.master, false, &title))
}

impl ModsFace {
    // Plants the mods face: picker, mod support box, frame rate unlock and the view slot.
    fn plant(cx: &mut Cx, parent: NodeId, facts: &Facts, seed: &Option<BrowseSeed>) -> ModsFace {
        let node = column(cx, parent, flow());
        let grid = GamePickerGrid::plant(cx, node, picker_props(facts));
        let section = column(cx, node, flow());
        let heading = GroupLabel::plant(cx, section, LabelProps::default());
        let group = GroupBox::plant(cx, section, BoxProps::default());
        let (card, toggle) = master_props(facts);
        let master = Switch::plant(cx, group.node, card, toggle);
        let rows = mods_settings().iter().map(|setting| SettingRow::plant(cx, group.node, setting)).collect();
        let setup_slot = column(cx, group.node, flow());
        let fps_slot = column(cx, node, flow());
        let view_slot = column(cx, node, flow());
        let mut face = ModsFace {
            node,
            grid,
            heading,
            master,
            rows,
            setup_slot,
            setup: None,
            fps_slot,
            fps: None,
            view_slot,
            view: None,
        };
        face.set(cx, facts, Changed::NONE, seed);
        face
    }

    // Redraws the face, swapping between the tools setup and the unsupported card as support changes.
    fn set(&mut self, cx: &mut Cx, facts: &Facts, changed: Changed, seed: &Option<BrowseSeed>) {
        self.grid.set(cx, picker_props(facts));
        self.heading.set(cx, LabelProps { label: t("settings.groups.modSupport"), ..LabelProps::default() });
        let (card, toggle) = master_props(facts);
        self.master.set(cx, card, toggle);
        for row in &mut self.rows {
            row.update(cx);
        }
        match (facts.status.supports_mods, self.setup.as_mut()) {
            (true, Some(Setup::Tools(tools))) => tools.set(cx, facts),
            (false, Some(Setup::Unsupported(card))) => card.set(cx, unsupported_props(facts)),
            (supported, _) => {
                match self.setup.take() {
                    Some(Setup::Tools(tools)) => tools.remove(cx),
                    Some(Setup::Unsupported(card)) => card.remove(cx),
                    None => {}
                }
                self.setup = Some(if supported {
                    Setup::Tools(Box::new(Tools::plant(cx, self.setup_slot, facts)))
                } else {
                    Setup::Unsupported(SettingCard::plant(cx, self.setup_slot, unsupported_props(facts)))
                });
            }
        }
        FpsUnlockSection::place(cx, self.fps_slot, &mut self.fps, facts.shown);
        match (facts.status.supports_mods, self.view.as_mut()) {
            (true, Some(view)) => view.set(cx, facts, changed, seed),
            (true, None) => self.view = Some(ViewSwitch::plant(cx, self.view_slot, facts, seed)),
            (false, _) => {
                if let Some(view) = self.view.take() {
                    view.remove(cx);
                }
            }
        }
    }

    // Passes the event to every part of the face, collecting asks and telling whether one took it.
    fn event(&mut self, cx: &mut Cx, event: &Event, asks: &mut Vec<Ask>) -> bool {
        let mut took = self.grid.event(cx, event).is_some();
        if let Some(on) = self.master.toggle.event(cx, event) {
            asks.push(Ask::Master(on));
        }
        for row in &mut self.rows {
            took |= row.event(cx, event);
        }
        if let Some(Setup::Tools(tools)) = self.setup.as_mut() {
            tools.event(cx, event, asks);
        }
        if let Some(section) = self.fps.as_mut() {
            took |= section.event(cx, event);
        }
        if let Some(view) = self.view.as_mut() {
            view.event(cx, event, asks);
        }
        took
    }

    // Removes every part of the face and the face itself.
    fn remove(self, cx: &mut Cx) {
        self.grid.remove(cx);
        for row in self.rows {
            row.remove(cx);
        }
        match self.setup {
            Some(Setup::Tools(tools)) => tools.remove(cx),
            Some(Setup::Unsupported(card)) => card.remove(cx),
            None => {}
        }
        if let Some(section) = self.fps {
            section.remove(cx);
        }
        if let Some(view) = self.view {
            view.remove(cx);
        }
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }
}

impl Face {
    // Plants the opt-in or mods face.
    pub(super) fn plant(cx: &mut Cx, parent: NodeId, kind: FaceKind, facts: &Facts, seed: &Option<BrowseSeed>) -> Face {
        match kind {
            FaceKind::OptIn => Face::OptIn(ModsOptIn::plant(cx, parent, opt_in_games(&facts.status), facts.shown)),
            FaceKind::Mods => Face::Mods(Box::new(ModsFace::plant(cx, parent, facts, seed))),
        }
    }

    // Returns which face this is.
    pub(super) fn kind(&self) -> FaceKind {
        match self {
            Face::OptIn(_) => FaceKind::OptIn,
            Face::Mods(_) => FaceKind::Mods,
        }
    }

    // Returns the face's root node.
    pub(super) fn node(&self) -> NodeId {
        match self {
            Face::OptIn(face) => face.node,
            Face::Mods(face) => face.node,
        }
    }

    // Redraws the face, relabelling the opt-in panel only when the language changed.
    pub(super) fn set(&mut self, cx: &mut Cx, facts: &Facts, changed: Changed, seed: &Option<BrowseSeed>) {
        match self {
            Face::OptIn(face) => {
                face.set(cx, opt_in_games(&facts.status), facts.shown, changed.meets(Changed::LANGUAGE));
            }
            Face::Mods(face) => face.set(cx, facts, changed, seed),
        }
    }

    // Passes the event to the face, turning the opt-in button's press into the turn-on ask.
    pub(super) fn event(&mut self, cx: &mut Cx, event: &Event, asks: &mut Vec<Ask>) -> bool {
        match self {
            Face::OptIn(face) => match face.event(cx, event) {
                Some(OptInOut::TurnOn) => {
                    asks.push(Ask::TurnOn);
                    true
                }
                Some(OptInOut::Took) => true,
                None => false,
            },
            Face::Mods(face) => face.event(cx, event, asks),
        }
    }

    // Passes a timer to the view switch of the mods face, telling whether it was its own.
    pub(super) fn timer(&mut self, cx: &mut Cx, id: u32, facts: &Facts, seed: &Option<BrowseSeed>) -> bool {
        match self {
            Face::Mods(face) => face.view.as_mut().is_some_and(|view| view.timer(cx, id, facts, seed)),
            Face::OptIn(_) => false,
        }
    }

    // Removes the face from the scene.
    pub(super) fn remove(self, cx: &mut Cx) {
        match self {
            Face::OptIn(face) => face.remove(cx),
            Face::Mods(face) => face.remove(cx),
        }
    }
}
