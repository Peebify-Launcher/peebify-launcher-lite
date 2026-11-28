// ------------ Shader PC ------------
// The right pane while This PC is picked: the graphics card and its driver, how many games are up to date with the
// four groups, and how full the driver's shader cache is with its three biggest games.

use peebify_ui::event::{Access, Event, Role};
use peebify_ui::look::{Align, Content, Dim, Direction, Edges, Style};
use peebify_ui::scene::{NodeId, Scene};
use peebify_ui::Color;

use super::shader_cards::{
    column, framed, grown, heading, hero, icon_tile, micro, pane, para, put, row, shown, swatch, warning_line, words,
    CardLink, Go, OptionsGroup,
};
use super::shader_charts::{ChartPart, StackBar};
use super::shader_navigator::{bucket_parts, up_to_date};
use crate::views::app::Cx;
use crate::views::components::ui::tooltip::{Hint, HintProps, Placement, WRAPPED};
use crate::views::components::ui::{flow, plain_text, plant_icon, plate, Icon};
use crate::views::lib::format::fmt_bytes;
use crate::views::lib::i18n::{t, tv, Arg};
use crate::views::lib::icons::{CPU, FLASK_CONICAL};
use crate::views::lib::ipc_shaders::{ShaderOverview, ShaderVendor};
use crate::views::lib::shaders::shader_game_name;
use crate::views::lib::shaders_cache::{
    cache_limit_bytes, cache_note_key, cache_warning, limit_text, per_game_text, CacheWarning,
};
use crate::views::lib::shaders_charts::{cache_slices, library_counts, LIBRARY_BUCKETS};
use crate::views::store::shader_store::master;
use crate::views::theme::{white, AMBER_200, AMBER_300};

const CACHE_GAMES_SHOWN: usize = 3;

// ------------ The Cache's Numbers ------------
// What the cache card shows: the size used (a fixed cap's own use), what it is against, the three biggest games and
// the rest as one part, any warning and the note when the size can't be read or changed.

#[derive(Clone, Debug, PartialEq)]
pub struct CacheModel {
    pub shown: f64,
    pub aside: String,
    pub parts: Vec<(ChartPart, String)>,
    pub max: f64,
    pub warning: Option<String>,
    pub note: Option<String>,
}

// Works out the cache card's size, what it is against, its three biggest games, warning and note.
pub fn cache_model(overview: &ShaderOverview, color_of: impl Fn(&str) -> Color) -> CacheModel {
    let cache = &overview.cache;
    let limit_bytes = cache_limit_bytes(cache);
    let fixed = cache.fixed_cap_bytes.is_some();
    let shown = if fixed { cache.cap_used_bytes.unwrap_or(0.0) } else { cache.used_bytes };
    let bar_limit = if fixed { None } else { limit_bytes };
    let slices = cache_slices(&overview.games, cache.used_bytes);
    let sliced: f64 = slices.iter().map(|slice| slice.bytes).sum();
    let max = bar_limit.unwrap_or(0.0).max(cache.used_bytes).max(sliced);
    let named: Vec<_> = slices.iter().filter(|slice| slice.game_id.is_some()).take(CACHE_GAMES_SHOWN).collect();
    let rest = sliced - named.iter().map(|slice| slice.bytes).sum::<f64>();
    let mut parts: Vec<(ChartPart, String)> = named
        .iter()
        .map(|slice| {
            let id = slice.game_id.clone().unwrap_or_default();
            let part = ChartPart { key: id.clone(), value: slice.bytes, color: color_of(&id) };
            (part, shader_game_name(&id))
        })
        .collect();
    if rest > 0.0 {
        let part = ChartPart { key: "other".to_string(), value: rest, color: white(0.35) };
        parts.push((part, t("shaders.overview.otherApps")));
    }
    let aside = match limit_bytes {
        Some(bytes) => tv("shaders.overview.ofLimit", &[("size", Arg::Text(fmt_bytes(bytes)))]),
        None => [per_game_text(cache), limit_text(cache.limit.as_ref())]
            .into_iter()
            .find(|text| !text.is_empty())
            .unwrap_or_else(|| t("shaders.overview.used")),
    };
    let warning = match (&cache.link_missing, cache_warning(cache)) {
        (Some(dir), _) => Some(tv("shaders.cache.linkMissing", &[("dir", Arg::Text(dir.clone()))])),
        (None, Some(CacheWarning::Default)) => Some(t("shaders.cache.warnDefault")),
        (None, Some(CacheWarning::Full)) => Some(t("shaders.cache.warnFull")),
        (None, Some(CacheWarning::FixedFull)) => Some(t("shaders.cache.warnFixedFull")),
        (None, None) => None,
    };
    let bare = cache.limit.is_none() && !truthy(cache.fixed_cap_bytes) && !truthy(cache.game_cap_bytes);
    let note = (warning.is_none() && bare).then(|| t(cache_note_key(cache)));
    CacheModel { shown, aside, parts, max, warning, note }
}

// Tells whether a number is set, not zero and not NaN.
fn truthy(n: Option<f64>) -> bool {
    n.is_some_and(|n| n != 0.0 && !n.is_nan())
}

// ------------ Legend ------------
// A swatch, a name and a number on one line under a bar.

struct Legend {
    node: NodeId,
    mark: NodeId,
    name: NodeId,
    value: NodeId,
}

// Plants one legend line with its swatch, name and number.
fn plant_legend(scene: &mut Scene, parent: NodeId) -> Legend {
    let node = put(scene, parent, Content::Group, row(8.0));
    let mark = swatch(scene, node, white(0.0));
    let name = put(scene, node, plain_text(), Style { grow: 1.0, ..grown() });
    let value = put(scene, node, plain_text(), Style { shrink: 0.0, ..flow() });
    Legend { node, mark, name, value }
}

// Sets a legend line's swatch colour, name and number.
fn set_legend(scene: &mut Scene, legend: &Legend, color: Color, name: &str, value: &str) {
    scene.set_content(legend.mark, Content::Box(plate(color, None, 2.0)));
    scene.set_content(legend.name, micro(name, white(0.7)));
    scene.set_content(legend.value, micro(value, white(1.0)));
}

// Adds or removes legend lines until there are exactly as many as asked.
fn fit_legend(scene: &mut Scene, parent: NodeId, rows: &mut Vec<Legend>, count: usize) {
    while rows.len() > count {
        if let Some(gone) = rows.pop() {
            scene.remove(gone.node);
        }
    }
    while rows.len() < count {
        rows.push(plant_legend(scene, parent));
    }
}

// Plants one of the two cards that sit side by side and wrap when narrow.
fn card(scene: &mut Scene, parent: NodeId, name: &str) -> NodeId {
    let node = pane(scene, parent, name);
    let style = Style { grow: 1.0, shrink: 1.0, basis: Dim::Px(280.0), padding: framed(Edges::all(20.0)), ..grown() };
    scene.set_style(node, Style { direction: Direction::Column, gap: (0.0, 16.0), ..style });
    node
}

// ------------ The Pane ------------
// The card's tile, full name and driver (with the Intel chip on Intel), then the two cards side by side, wrapping
// when narrow.

pub struct PcPane {
    pub node: NodeId,
    name: NodeId,
    driver: NodeId,
    intel: (Hint, NodeId),
    intel_text: NodeId,
    games_title: NodeId,
    games_hero: NodeId,
    games_bar: StackBar,
    games_legend: NodeId,
    games_rows: Vec<Legend>,
    cache_title: NodeId,
    change: CardLink,
    cache_hero: NodeId,
    cache_aside: NodeId,
    cache_empty: NodeId,
    cache_bar: StackBar,
    cache_legend: NodeId,
    cache_rows: Vec<Legend>,
    warning: (NodeId, NodeId),
    note: NodeId,
    can_change: bool,
}

impl PcPane {
    // Plants the This PC pane with the card's heading and driver, the games card and the cache card.
    pub fn plant(cx: &mut Cx, parent: NodeId) -> Option<PcPane> {
        let scene = cx.scene()?;
        let node = put(scene, parent, Content::Group, column(20.0));
        let head = put(scene, node, Content::Group, row(16.0));
        icon_tile(scene, head, (56.0, 12.0, white(0.05)), Icon { shape: CPU, size: 24.0, spin: false });
        let info = put(scene, head, Content::Group, Style { grow: 1.0, min: (Dim::Px(0.0), Dim::Auto), ..column(5.0) });
        let name = put(scene, info, plain_text(), grown());
        let line =
            put(scene, info, Content::Group, Style { wrap: true, align: Align::Center, gap: (12.0, 4.0), ..flow() });
        let driver = put(scene, line, plain_text(), flow());
        let slot = put(scene, line, Content::Group, shown(flow(), false));
        let tip =
            HintProps { tip: Some(t("shaders.page.intelTip")), placement: Placement::Bottom, wrap: Some(WRAPPED) };
        let hint = Hint::plant(cx, slot, tip);
        let scene = cx.scene()?;
        scene.set_style(hint.node, row(6.0));
        plant_icon(scene, hint.node, Icon { shape: FLASK_CONICAL, size: 14.0, spin: false }, AMBER_200);
        let intel_text = put(scene, hint.node, plain_text(), flow());
        let cards =
            put(scene, node, Content::Group, Style { wrap: true, align: Align::Stretch, gap: (20.0, 20.0), ..flow() });
        let games = card(scene, cards, &t("shaders.pc.upToDate"));
        let games_title = put(scene, games, plain_text(), grown());
        let games_hero = put(scene, games, plain_text(), flow());
        let games_bar = StackBar::plant(cx, games);
        let scene = cx.scene()?;
        let games_legend = put(scene, games, Content::Group, column(9.0));
        let cache = card(scene, cards, &t("shaders.pc.cache"));
        let top = put(scene, cache, Content::Group, Style { justify: Align::Between, gap: (12.0, 0.0), ..row(12.0) });
        let cache_title = put(scene, top, plain_text(), grown());
        let change = CardLink::plant(cx, top, &t("shaders.cache.change"));
        let scene = cx.scene()?;
        let headline =
            put(scene, cache, Content::Group, Style { wrap: true, align: Align::Baseline, gap: (8.0, 4.0), ..flow() });
        let cache_hero = put(scene, headline, plain_text(), flow());
        let cache_aside = put(scene, headline, plain_text(), grown());
        let cache_empty = put(scene, cache, plain_text(), grown());
        let cache_bar = StackBar::plant(cx, cache);
        let scene = cx.scene()?;
        let cache_legend = put(scene, cache, Content::Group, column(9.0));
        let warning = warning_line(scene, cache, 14.0, AMBER_300);
        let note = put(scene, cache, plain_text(), grown());
        let mut pane = PcPane {
            node,
            name,
            driver,
            intel: (hint, slot),
            intel_text,
            games_title,
            games_hero,
            games_bar,
            games_legend,
            games_rows: Vec::new(),
            cache_title,
            change,
            cache_hero,
            cache_aside,
            cache_empty,
            cache_bar,
            cache_legend,
            cache_rows: Vec::new(),
            warning,
            note,
            can_change: false,
        };
        pane.update(cx);
        Some(pane)
    }

    // Redraws the card's name, driver, Intel chip, both bars, their legends, the warning and the note.
    pub fn update(&mut self, cx: &mut Cx) {
        let Some(overview) = cx.stores.shaders.overview.clone() else {
            return;
        };
        let on = master(&cx.stores.settings.values);
        let counts = library_counts(&overview.games, on);
        let (parts, label) = bucket_parts(&counts);
        self.games_bar.set(cx, parts.clone(), overview.games.len() as f64, &label);
        let customization = &cx.stores.customization;
        let model = cache_model(&overview, |id| customization.game_color(id));
        let cache_label =
            model.parts.iter().map(|(part, name)| format!("{name} {}", fmt_bytes(part.value))).collect::<Vec<_>>();
        let cache_parts: Vec<ChartPart> = model.parts.iter().map(|(part, _)| part.clone()).collect();
        self.cache_bar.set(cx, cache_parts, model.max, &cache_label.join(", "));
        self.change.set(cx, &t("shaders.cache.change"));
        self.can_change = overview.cache.can_change;
        let gpu = overview.gpu.clone().unwrap_or_default();
        let Some(scene) = cx.scene() else {
            return;
        };
        scene.set_content(self.name, heading(&gpu.name));
        scene.set_access(self.name, Access::new(Role::Heading(2), &gpu.name));
        let version =
            if gpu.driver_version.is_empty() { t("shaders.page.driverUnknown") } else { gpu.driver_version.clone() };
        let driver = tv("shaders.pc.driver", &[("version", Arg::Text(version))]);
        let mut look = words(&driver, 12.5, 400, white(0.7));
        look.tabular = true;
        scene.set_content(self.driver, Content::Text(look));
        scene.set_content(self.intel_text, Content::Text(words(&t("shaders.page.intel"), 12.5, 400, AMBER_200)));
        scene.set_style(self.intel.1, shown(flow(), gpu.vendor == ShaderVendor::Intel));
        scene.set_content(self.games_title, micro(&t("shaders.pc.upToDate"), white(0.55)));
        scene.set_content(self.games_hero, hero(&up_to_date(&counts, overview.games.len())));
        fit_legend(scene, self.games_legend, &mut self.games_rows, LIBRARY_BUCKETS.len());
        for ((legend, bucket), part) in self.games_rows.iter().zip(LIBRARY_BUCKETS).zip(&parts) {
            let name = t(&format!("shaders.buckets.{}", bucket.as_str()));
            set_legend(scene, legend, part.color, &name, &counts.of(*bucket).to_string());
        }
        scene.set_content(self.cache_title, micro(&t("shaders.pc.cache"), white(0.55)));
        scene.set_style(self.change.node, shown(Style { shrink: 0.0, ..flow() }, self.can_change));
        scene.set_content(self.cache_hero, hero(&fmt_bytes(model.shown)));
        scene.set_content(self.cache_aside, micro(&model.aside, white(0.55)));
        let charted = !model.parts.is_empty();
        scene.set_content(self.cache_empty, para(&t("shaders.overview.byGameEmpty"), 12.5, white(0.55)));
        scene.set_style(self.cache_empty, shown(grown(), !charted));
        scene.set_style(
            self.cache_bar.node,
            shown(Style { size: (Dim::Auto, Dim::Px(8.0)), shrink: 0.0, ..flow() }, charted),
        );
        fit_legend(scene, self.cache_legend, &mut self.cache_rows, model.parts.len());
        for (legend, (part, name)) in self.cache_rows.iter().zip(&model.parts) {
            set_legend(scene, legend, part.color, name, &fmt_bytes(part.value));
        }
        let warned = model.warning.clone().unwrap_or_default();
        scene.set_content(self.warning.1, para(&warned, 12.5, AMBER_300));
        scene.set_style(
            self.warning.0,
            shown(Style { align: Align::Start, gap: (8.0, 0.0), ..grown() }, model.warning.is_some()),
        );
        scene.set_content(self.note, para(&model.note.clone().unwrap_or_default(), 12.5, white(0.55)));
        scene.set_style(self.note, shown(grown(), model.note.is_some()));
    }

    // Opens the cache group of the Options when Change is pressed and the limit can be changed.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<Go> {
        self.intel.0.event(cx, event);
        if self.can_change && self.change.event(cx, event).is_some() {
            return Some(Go::to(OptionsGroup::Cache));
        }
        None
    }

    // Takes the shortcut's keys off the screen.
    pub fn remove(self, cx: &mut Cx) {
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }
}

// ------------ Tests ------------
// The cache card's parts, aside, warnings and note.

#[cfg(test)]
mod tests {
    use super::*;
    use crate::views::lib::ipc_shaders::{ShaderCache, ShaderCacheLimit, ShaderGameStatus};

    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;

    fn game(id: &str, bytes: f64) -> ShaderGameStatus {
        ShaderGameStatus { game_id: id.to_string(), cache_bytes: Some(bytes), ..ShaderGameStatus::default() }
    }

    #[test]
    fn the_cache_card_names_the_three_biggest_games_and_the_rest_as_other() {
        let games = vec![game("genshin", 5.0), game("zzz", 4.0), game("wuwa", 3.0), game("hsr", 2.0), game("bd2", 1.0)];
        let cache = ShaderCache { used_bytes: 20.0, ..ShaderCache::default() };
        let overview = ShaderOverview { games, cache, ..ShaderOverview::default() };
        let model = cache_model(&overview, |_| white(1.0));
        let keys: Vec<&str> = model.parts.iter().map(|(part, _)| part.key.as_str()).collect();
        assert_eq!(keys, ["genshin", "zzz", "wuwa", "other"]);
        assert_eq!(model.parts[3].0.value, 8.0);
        assert_eq!((model.max, model.shown), (20.0, 20.0));
        assert_eq!(model.note, Some(t("shaders.cache.cantChange")));
        assert!(model.warning.is_none());
    }

    #[test]
    fn a_limit_sets_the_aside_and_the_warning() {
        let limit = ShaderCacheLimit { raw: 4096.0, is_default: false, bytes: Some(4.0 * GIB), off: false };
        let cache =
            ShaderCache { used_bytes: 3.5 * GIB, limit: Some(limit), free_bytes: Some(GIB), ..ShaderCache::default() };
        let overview = ShaderOverview { games: vec![game("genshin", GIB)], cache, ..ShaderOverview::default() };
        let model = cache_model(&overview, |_| white(1.0));
        assert_eq!(model.aside, tv("shaders.overview.ofLimit", &[("size", Arg::Text(fmt_bytes(4.0 * GIB)))]));
        assert_eq!(model.warning, Some(t("shaders.cache.warnFull")));
        assert_eq!((model.note, model.max), (None, 4.0 * GIB));
        let missing = ShaderCache { link_missing: Some("D:\\Cache".to_string()), ..overview.cache.clone() };
        let model = cache_model(&ShaderOverview { cache: missing, ..overview }, |_| white(1.0));
        assert_eq!(
            model.warning,
            Some(tv("shaders.cache.linkMissing", &[("dir", Arg::Text("D:\\Cache".to_string()))]))
        );
    }

    #[test]
    fn a_fixed_cap_shows_its_own_use() {
        let cache = ShaderCache {
            used_bytes: 10.0 * GIB,
            fixed_cap_bytes: Some(4.0 * GIB),
            cap_used_bytes: Some(3.9 * GIB),
            ..ShaderCache::default()
        };
        let overview = ShaderOverview { cache, ..ShaderOverview::default() };
        let model = cache_model(&overview, |_| white(1.0));
        assert_eq!(model.shown, 3.9 * GIB);
        assert_eq!(model.warning, Some(t("shaders.cache.warnFixedFull")));
        assert_eq!(model.parts.len(), 1);
    }
}
