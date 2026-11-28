// ------------ Accessibility ------------
// The tree a screen reader reads, built from the same nodes as the visuals: the adapter installed on a window, the
// sync when a node's meaning changes, the actions a reader asks for, and spoken announcements.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::rc::Rc;
use std::sync::mpsc::{self, Receiver, Sender};

use accesskit::{
    ActionData, ActionHandler, ActionRequest, ActivationHandler, AriaCurrent, Node, Toggled, TreeId, TreeInfo,
    TreeUpdate,
};
use accesskit_windows::{QueuedEvents, SubclassingAdapter};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Accessibility::UiaClientsAreListening;
use windows::Win32::UI::WindowsAndMessaging::{GetPropW, GetWindowTextW, IsWindow, IsWindowVisible};

use crate::event::{Access, Action, Event, Focus, Hit, Live, Role, Value};
use crate::look::{Content, Display};
use crate::scene::{Dirty, NodeId, Scene};
use crate::surface::{self, WindowEvent};
use crate::thread::{Poster, Ui};
use crate::window::{self, WindowId};
use crate::{field, focus, scroll, stage};

type Key = accesskit::NodeId;

const ROOT: Key = accesskit::NodeId(0);
const ANNOUNCER: Key = accesskit::NodeId(u64::MAX);
const DOT: accesskit::Rect = accesskit::Rect { x0: 0.0, y0: 0.0, x1: 1.0, y1: 1.0 };
const PROP: PCWSTR = w!("AccessKitAdapter");
const MASK: char = '\u{2022}';

// ------------ The Adapter Of A Window ------------
// One adapter per window, kept in the UI's slot: installed right after the window exists and before anything is
// shown, so the first question a reader asks already finds the tree. A closed window's adapter is let go.

struct Bridge {
    window: WindowId,
    hwnd: isize,
    adapter: SubclassingAdapter,
    tree: Rc<RefCell<Tree>>,
    missed: Rc<Cell<bool>>,
    asked: Receiver<ActionRequest>,
}

#[derive(Default)]
struct Bridges(Vec<Bridge>);

// Puts a screen-reader adapter on a window that has not been shown yet, once per window.
pub fn install(ui: &mut Ui, window: WindowId) {
    let Some(hwnd) = window::hwnd(ui, window).filter(|_| find(ui, window).is_none()) else {
        return;
    };
    let handle = HWND(hwnd as _);
    if unsafe { IsWindowVisible(handle) }.as_bool() {
        log::error!("The screen-reader tree was not installed: its window had already been shown");
        return;
    }
    if !unsafe { GetPropW(handle, PROP) }.0.is_null() {
        return;
    }
    let tree = Rc::new(RefCell::new(Tree::new(named(handle))));
    let missed = Rc::new(Cell::new(false));
    let (tell, asked) = mpsc::channel();
    let forward = Forward { tell, poster: ui.poster(), window };
    let activate = Activate { tree: tree.clone(), missed: missed.clone(), poster: ui.poster() };
    let made = catch_unwind(AssertUnwindSafe(|| {
        SubclassingAdapter::new(accesskit_windows::HWND(hwnd as _), activate, forward)
    }));
    let Ok(adapter) = made else {
        log::error!("The screen-reader tree could not be installed on a window");
        return;
    };
    ui.slot::<Bridges>().0.push(Bridge { window, hwnd, adapter, tree, missed, asked });
    ui.at_turn_end(prune);
    ui.on_quit(leave_all);
}

// Returns the adapter bridge of a window, if it has one.
fn find(ui: &mut Ui, window: WindowId) -> Option<&mut Bridge> {
    ui.slot::<Bridges>().0.iter_mut().find(|bridge| bridge.window == window)
}

// Returns the window's title text, used to name the tree's root.
fn named(handle: HWND) -> String {
    let mut buffer = [0u16; 256];
    let length = usize::try_from(unsafe { GetWindowTextW(handle, &mut buffer) }).unwrap_or(0);
    String::from_utf16_lossy(&buffer[..length.min(buffer.len())])
}

// Lets go of the adapters of windows that have closed.
fn prune(ui: &mut Ui) {
    let bridges = std::mem::take(&mut ui.slot::<Bridges>().0);
    let (kept, gone): (Vec<Bridge>, Vec<Bridge>) =
        bridges.into_iter().partition(|bridge| window::hwnd(ui, bridge.window).is_some());
    ui.slot::<Bridges>().0 = kept;
    gone.into_iter().for_each(let_go);
}

// Lets go of every adapter when the UI quits.
fn leave_all(ui: &mut Ui) {
    for bridge in std::mem::take(&mut ui.slot::<Bridges>().0) {
        let_go(bridge);
    }
}

// Drops an adapter, logging instead of crashing when it fails to come off cleanly.
fn let_go(bridge: Bridge) {
    if catch_unwind(AssertUnwindSafe(|| drop(bridge))).is_err() {
        log::warn!("A window's screen-reader tree could not be taken off cleanly");
    }
}

// ------------ What A Reader Asks ------------
// Requests arrive on a reader's thread and post one job that takes every waiting request.
// Focus is handled first, a disabled node refuses all but scrolling, and events wait until the scene is handed back.

struct Forward {
    tell: Sender<ActionRequest>,
    poster: Poster,
    window: WindowId,
}

impl ActionHandler for Forward {
    // Queues a reader's request for the UI thread and posts a job to handle it.
    fn do_action(&mut self, request: ActionRequest) {
        if self.tell.send(request).is_ok() {
            let window = self.window;
            self.poster.post(move |ui| act(ui, window));
        }
    }
}

struct Activate {
    tree: Rc<RefCell<Tree>>,
    missed: Rc<Cell<bool>>,
    poster: Poster,
}

impl ActivationHandler for Activate {
    // Hands the reader the kept tree and asks for the whole tree on the next flush.
    fn request_initial_tree(&mut self) -> Option<TreeUpdate> {
        let whole = self.tree.try_borrow().ok().map(|tree| tree.whole());
        self.missed.set(true);
        self.poster.post(|ui| ui.mark());
        whole
    }
}

// Carries out every waiting reader request on a window and delivers the resulting events.
fn act(ui: &mut Ui, window: WindowId) {
    let asked = find(ui, window).map(|bridge| ordered(bridge.asked.try_iter()));
    let Some(wanted) = asked.filter(|wanted| !wanted.is_empty()) else {
        return;
    };
    let events = stage::lend(ui, window, |_, scene, _| route(scene, &wanted)).unwrap_or_default();
    for event in events {
        surface::deliver(ui, window, WindowEvent::Input(event));
    }
    ui.mark();
}

// Turns reader requests into node actions, with focus requests first.
fn ordered(asked: impl IntoIterator<Item = ActionRequest>) -> Vec<(NodeId, Action)> {
    let mut wanted: Vec<(NodeId, Action)> = asked.into_iter().filter_map(|request| wanted(&request)).collect();
    wanted.sort_by_key(|(_, action)| *action != Action::Focus);
    wanted
}

// Maps one reader request to a node and action, or none for unsupported or invalid requests.
fn wanted(request: &ActionRequest) -> Option<(NodeId, Action)> {
    if request.target_tree != TreeId::ROOT || request.target_node == ANNOUNCER {
        return None;
    }
    let action = match (request.action, &request.data) {
        (accesskit::Action::Click, _) => Action::Click,
        (accesskit::Action::Focus, _) => Action::Focus,
        (accesskit::Action::Increment, _) => Action::Increment,
        (accesskit::Action::Decrement, _) => Action::Decrement,
        (accesskit::Action::ScrollIntoView, _) => Action::ScrollIntoView,
        (accesskit::Action::Expand, _) => Action::Expand,
        (accesskit::Action::Collapse, _) => Action::Collapse,
        (accesskit::Action::SetValue, Some(ActionData::NumericValue(value))) => Action::SetValue(*value),
        (accesskit::Action::SetValue, Some(ActionData::Value(text))) => Action::SetValue(text.trim().parse().ok()?),
        _ => return None,
    };
    let finite = !matches!(action, Action::SetValue(value) if !value.is_finite());
    finite.then(|| (node_of(request.target_node), action))
}

// Applies focus and scrolling for the requested actions and returns the events to deliver.
fn route(scene: &mut Scene, wanted: &[(NodeId, Action)]) -> Vec<Event> {
    let mut events = Vec::new();
    for &(node, action) in wanted {
        if scene.content(node).is_none() {
            continue;
        }
        let input = *scene.input(node);
        if input.refused() && action != Action::ScrollIntoView {
            continue;
        }
        match action {
            Action::Focus if input.focus == Focus::None => continue,
            Action::Focus => focus::focus(scene, Some(node), true),
            Action::ScrollIntoView => {
                if let Some(viewport) = viewport(scene, node) {
                    scroll::into_view(scene, viewport, node);
                }
            }
            _ => {}
        }
        events.push(Event::Access { node, action });
    }
    events
}

// Returns the nearest scroll viewport above a node, if any.
fn viewport(scene: &Scene, node: NodeId) -> Option<NodeId> {
    let mut up = std::iter::successors(scene.parent(node), |id| scene.parent(*id));
    up.find(|id| matches!(scene.content(*id), Some(Content::Scroll(_))))
}

// ------------ Sync And Announcements ------------
// The tree is synced only while a reader is active, and a newly active reader gets the whole tree on the next flush.
// Spoken words use one live line under the root, and events wait until every borrow has ended.

// Brings a window's reader tree up to date during a flush, only while a reader is active.
pub(crate) fn sync(ui: &mut Ui, window: WindowId, scene: &mut Scene) {
    let scale = window::scale(ui, window);
    let Some(bridge) = find(ui, window) else {
        return;
    };
    let Bridge { adapter, tree, missed, hwnd, .. } = bridge;
    let update = || match tree.try_borrow_mut() {
        Ok(mut tree) => {
            tree.whole |= missed.replace(false);
            tree.refresh(scene, scale).unwrap_or_else(|| tree.same())
        }
        Err(_) => {
            missed.set(true);
            TreeUpdate { nodes: Vec::new(), tree: None, tree_id: TreeId::ROOT, focus: ROOT }
        }
    };
    match catch_unwind(AssertUnwindSafe(|| adapter.update_if_active(update))) {
        Ok(queued) => raise(queued, *hwnd),
        Err(_) => {
            log::error!("The screen-reader tree refused an update; the whole tree goes again next time");
            missed.set(true);
        }
    }
}

// Speaks a text through the window's live line, repeating it when it matches the last one.
pub fn announce(ui: &mut Ui, window: WindowId, text: &str, live: Live) {
    let Some(bridge) = find(ui, window) else {
        return;
    };
    let spoken = bridge.tree.try_borrow_mut().map(|mut tree| tree.speak(text, live));
    for update in spoken.unwrap_or_default() {
        let queued = send(bridge, update);
        raise(queued, bridge.hwnd);
    }
}

// Hands one update to the adapter, marking the whole tree for resending if it refuses.
fn send(bridge: &mut Bridge, update: TreeUpdate) -> Option<QueuedEvents> {
    let Bridge { adapter, tree, .. } = bridge;
    match catch_unwind(AssertUnwindSafe(|| adapter.update_if_active(move || update))) {
        Ok(queued) => queued,
        Err(_) => {
            log::error!("The screen-reader tree refused an update; the whole tree goes again next time");
            if let Ok(mut tree) = tree.try_borrow_mut() {
                tree.whole = true;
            }
            None
        }
    }
}

// Raises queued reader events, but only on a live window while a reader listens.
fn raise(queued: Option<QueuedEvents>, hwnd: isize) {
    let heard = || unsafe { IsWindow(Some(HWND(hwnd as _))).as_bool() && UiaClientsAreListening().as_bool() };
    let Some(queued) = queued.filter(|_| heard()) else {
        return;
    };
    if catch_unwind(AssertUnwindSafe(|| queued.raise())).is_err() {
        log::warn!("A screen reader could not be told of a change");
    }
}

// ------------ The Kept Tree ------------
// What the adapter was last given: each node's meaning, rebuilt only when marked, and its scene-shaped parts.
// Only nodes that differ are sent, each update carrying the focus.

struct Tree {
    title: String,
    kept: HashMap<Key, Kept>,
    focus: Key,
    whole: bool,
}

struct Kept {
    base: Node,
    made: Made,
}

#[derive(Default, PartialEq)]
struct Made {
    children: Vec<Key>,
    bounds: Option<accesskit::Rect>,
    set: Option<usize>,
    label: Option<Key>,
}

impl Tree {
    // Creates a tree with a root named after the window and an empty announcement line.
    fn new(title: String) -> Tree {
        let mut root = Node::new(accesskit::Role::Window);
        if !title.is_empty() {
            root.set_label(title.as_str());
        }
        let root = Kept { base: root, made: Made { children: vec![ANNOUNCER], ..Made::default() } };
        let line = Kept { base: announcer("", Live::Polite), made: Made { bounds: Some(DOT), ..Made::default() } };
        Tree { title, kept: HashMap::from([(ROOT, root), (ANNOUNCER, line)]), focus: ROOT, whole: false }
    }

    // Returns every kept node as one full update.
    fn whole(&self) -> TreeUpdate {
        let nodes = self.kept.iter().map(|(key, kept)| (*key, dress(&kept.base, &kept.made))).collect();
        TreeUpdate { nodes, tree: Some(TreeInfo::new(ROOT)), tree_id: TreeId::ROOT, focus: self.focus }
    }

    // Rebuilds the tree from the scene and returns only the changed nodes, or none when nothing changed.
    fn refresh(&mut self, scene: &mut Scene, scale: f32) -> Option<TreeUpdate> {
        let (kept, title) = (&self.kept, self.title.as_str());
        let mut gather = Gather { scene: &*scene, scale, kept, title, found: Vec::new(), marked: Vec::new() };
        gather.visit(scene.root(), None);
        let Gather { found, marked, .. } = gather;
        for id in marked {
            scene.clear_dirty(id, Dirty::ACCESS);
        }
        let alive: HashSet<Key> = found.iter().map(|found| found.key).chain([ANNOUNCER]).collect();
        let focus = focused(scene, &alive);
        let whole = std::mem::take(&mut self.whole);
        let mut old = std::mem::take(&mut self.kept);
        let mut nodes = Vec::new();
        for Found { key, base, mut made } in found {
            if key == ROOT {
                made.children.push(ANNOUNCER);
            }
            made.label = made.label.filter(|label| alive.contains(label));
            let was = old.remove(&key);
            let same = |was: &Kept| was.made == made && base.as_ref().is_none_or(|base| *base == was.base);
            let unchanged = !whole && was.as_ref().is_some_and(same);
            let base = match (base, was) {
                (_, Some(was)) if unchanged => {
                    self.kept.insert(key, was);
                    continue;
                }
                (Some(base), _) | (None, Some(Kept { base, .. })) => base,
                (None, None) => continue,
            };
            nodes.push((key, dress(&base, &made)));
            self.kept.insert(key, Kept { base, made });
        }
        if let Some(line) = old.remove(&ANNOUNCER) {
            if whole {
                nodes.push((ANNOUNCER, dress(&line.base, &line.made)));
            }
            self.kept.insert(ANNOUNCER, line);
        }
        if nodes.is_empty() && focus == self.focus && !whole {
            return None;
        }
        self.focus = focus;
        Some(TreeUpdate { nodes, tree: whole.then(|| TreeInfo::new(ROOT)), tree_id: TreeId::ROOT, focus })
    }

    // Returns an update with no nodes that only restates the focus.
    fn same(&self) -> TreeUpdate {
        TreeUpdate { nodes: Vec::new(), tree: None, tree_id: TreeId::ROOT, focus: self.focus }
    }

    // Returns the updates that make the live line speak a text, clearing it first when it repeats.
    fn speak(&mut self, text: &str, live: Live) -> Vec<TreeUpdate> {
        let focus = self.focus;
        let Some(line) = self.kept.get_mut(&ANNOUNCER).filter(|_| live != Live::Off) else {
            return Vec::new();
        };
        let mut updates = Vec::new();
        let mut say = |line: &mut Kept, text: &str| {
            line.base = announcer(text, live);
            let nodes = vec![(ANNOUNCER, dress(&line.base, &line.made))];
            updates.push(TreeUpdate { nodes, tree: None, tree_id: TreeId::ROOT, focus });
        };
        if line.base.value() == Some(text) {
            say(line, "");
        }
        say(line, text);
        updates
    }
}

// Returns the nearest node in the tree at or above the focused node, else the root.
fn focused(scene: &Scene, alive: &HashSet<Key>) -> Key {
    let up = std::iter::successors(focus::focused(scene), |id| scene.parent(*id));
    up.map(key).find(|own| alive.contains(own)).unwrap_or(ROOT)
}

// ------------ Gathering ------------
// One walk over the scene: a node with an Access is in the tree, a bare text is static text, others pass children up.
// Hidden subtrees are left out, a control's descendants only lend it their words, and bounds are in physical px.

struct Gather<'a> {
    scene: &'a Scene,
    scale: f32,
    kept: &'a HashMap<Key, Kept>,
    title: &'a str,
    found: Vec<Found>,
    marked: Vec<NodeId>,
}

struct Found {
    key: Key,
    base: Option<Node>,
    made: Made,
}

#[derive(Clone, Copy)]
enum Kind<'a> {
    Root(Option<&'a Access>),
    Own(&'a Access),
    Text(&'a str),
}

#[derive(Default)]
struct Cover {
    said: Vec<String>,
    touched: bool,
}

impl Gather<'_> {
    // Gathers a node and its subtree into the tree, or into the words of the control that covers it.
    fn visit(&mut self, id: NodeId, cover: Option<&mut Cover>) -> Vec<(Key, Option<usize>)> {
        let scene = self.scene;
        let Some(node) = scene.node(id) else {
            return Vec::new();
        };
        let root = id == scene.root();
        let access = node.access.as_ref();
        if !root && (node.style.display == Display::None || access.is_some_and(|access| access.hidden)) {
            return Vec::new();
        }
        let touched = node.dirty.contains(Dirty::ACCESS);
        self.marked.extend(touched.then_some(id));
        if let Some(cover) = cover {
            cover.touched |= touched;
            let named = access.map(|access| access.name.as_str()).filter(|name| !name.is_empty());
            cover.said.extend(named.or_else(|| text_of(&node.content)).map(|words| words.trim().to_string()));
            let mut quiet = Cover::default();
            for child in &node.children {
                let inner = if named.is_some() { &mut quiet } else { &mut *cover };
                self.visit(*child, Some(inner));
            }
            cover.touched |= quiet.touched;
            return Vec::new();
        }
        let kind = match (root, access, text_of(&node.content)) {
            (true, _, _) => Kind::Root(access),
            (false, Some(access), _) => Kind::Own(access),
            (false, None, Some(text)) => Kind::Text(text),
            (false, None, None) => return node.children.iter().flat_map(|child| self.visit(*child, None)).collect(),
        };
        let covering = matches!(kind, Kind::Text(_)) || matches!(kind, Kind::Own(access) if covers(access.role));
        let mut cover = Cover::default();
        if let (Kind::Own(_), Some(text)) = (kind, text_of(&node.content)) {
            cover.said.push(text.trim().to_string());
        }
        let mut children = Vec::new();
        for child in &node.children {
            children.extend(self.visit(*child, covering.then_some(&mut cover)));
        }
        let own = key(id);
        let set = children.iter().filter_map(|(_, size)| *size).max();
        let bounds = if root { None } else { bounds(scene, id, self.scale) };
        let label = access.and_then(|access| access.labelled_by).map(key);
        let made = Made { children: children.into_iter().map(|(child, _)| child).collect(), bounds, set, label };
        let fresh = touched || cover.touched || !self.kept.contains_key(&own);
        let base = fresh.then(|| describe(scene, id, &kind, self.title, &cover.said.join(" ")));
        self.found.push(Found { key: own, base, made });
        vec![(own, access.and_then(|access| access.position).map(|(_, size)| size))]
    }
}

// Returns a node's text when it is a text with something besides spaces in it.
pub(crate) fn text_of(content: &Content) -> Option<&str> {
    match content {
        Content::Text(look) if !look.text.trim().is_empty() => Some(look.text.as_str()),
        _ => None,
    }
}

// Returns a node's resting bounds in physical px of the client area, or none when it has no size.
pub(crate) fn bounds(scene: &Scene, id: NodeId, scale: f32) -> Option<accesskit::Rect> {
    let node = scene.node(id)?;
    let own = node.laid.unwrap_or(node.rect);
    if own.w <= 0.0 || own.h <= 0.0 {
        return None;
    }
    let world = scene.world(id);
    let corners = [(0.0, 0.0), (own.w, 0.0), (0.0, own.h), (own.w, own.h)]
        .map(|(x, y)| (world.M31 + x * world.M11 + y * world.M21, world.M32 + x * world.M12 + y * world.M22));
    let start = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
    let (left, top, right, bottom) = corners
        .into_iter()
        .fold(start, |edges, (x, y)| (edges.0.min(x), edges.1.min(y), edges.2.max(x), edges.3.max(y)));
    let px = |value: f32| f64::from((value * scale).round());
    Some(accesskit::Rect { x0: px(left), y0: px(top), x1: px(right), y1: px(bottom) })
}

// Turns a scene node id into a reader node id.
fn key(id: NodeId) -> Key {
    accesskit::NodeId((u64::from(id.generation) << 32) | u64::from(id.index))
}

// Turns a reader node id back into a scene node id.
fn node_of(key: Key) -> NodeId {
    NodeId { index: key.0 as u32, generation: (key.0 >> 32) as u32 }
}

// ------------ Describing A Node ------------
// One node's meaning as the adapter reads it: role, name, value, states and the actions it takes, then the parts
// that follow the scene's shape put on top. A control's name comes from its own `Access` or from its words inside.

// Builds a node's role, name, value, states and offered actions for the reader.
fn describe(scene: &Scene, id: NodeId, kind: &Kind, title: &str, inner: &str) -> Node {
    use accesskit::Action as Kit;
    let access = match kind {
        Kind::Root(access) => {
            let mut node = Node::new(accesskit::Role::Window);
            let name = access.map(|access| access.name.as_str()).filter(|name| !name.is_empty()).unwrap_or(title);
            if !name.is_empty() {
                node.set_label(name);
            }
            return node;
        }
        Kind::Text(text) => {
            let mut node = Node::new(accesskit::Role::Label);
            node.set_value(*text);
            return node;
        }
        Kind::Own(access) => *access,
    };
    let field = match scene.content(id) {
        Some(Content::Field(look)) => Some(look),
        _ => None,
    };
    let role = role_of(access.role, field.is_some_and(|look| look.mask));
    let mut node = Node::new(role);
    let name = if access.name.is_empty() { inner } else { access.name.as_str() };
    match (name.is_empty(), role) {
        (true, _) => {}
        (false, accesskit::Role::Label) => node.set_value(name),
        (false, _) => node.set_label(name),
    }
    if let Some(description) = &access.description {
        node.set_description(description.as_str());
    }
    match (&access.value, field) {
        (Some(Value::Text(text)), _) => node.set_value(text.as_str()),
        (Some(Value::Number { now, min, max, step }), _) => {
            node.set_numeric_value(*now);
            node.set_min_numeric_value(*min);
            node.set_max_numeric_value(*max);
            if *step > 0.0 {
                node.set_numeric_value_step(*step);
            }
        }
        (None, Some(look)) => {
            let value = field::value(scene, id);
            node.set_value(if look.mask { MASK.to_string().repeat(value.chars().count()) } else { value });
        }
        (None, None) => {}
    }
    if let Some(look) = field.filter(|look| !look.placeholder.is_empty()) {
        node.set_placeholder(look.placeholder.as_str());
    }
    state(&mut node, access);
    let input = scene.input(id);
    let ranged = matches!(access.value, Some(Value::Number { .. }));
    let offered: [(bool, &[Kit]); 4] = [
        (!input.refused() && input.focus != Focus::None, &[Kit::Focus, Kit::ScrollIntoView]),
        (!input.refused() && access.expanded.is_some(), &[Kit::Expand, Kit::Collapse]),
        (!input.refused() && ranged, &[Kit::Increment, Kit::Decrement, Kit::SetValue]),
        (input.hit == Hit::Box || clickable(access.role), &[Kit::Click]),
    ];
    for action in offered.into_iter().filter(|(on, _)| *on).flat_map(|(_, actions)| actions) {
        node.add_action(*action);
    }
    if input.refused() {
        node.set_disabled();
    }
    node
}

// Copies heading level, checked, expanded, selected, current, live, position and modal states onto a node.
fn state(node: &mut Node, access: &Access) {
    if let Role::Heading(level) = access.role {
        node.set_level(usize::from(level));
    }
    if let Some(checked) = access.checked {
        node.set_toggled(if checked { Toggled::True } else { Toggled::False });
    }
    if let Some(expanded) = access.expanded {
        node.set_expanded(expanded);
    }
    if let Some(selected) = access.selected {
        node.set_selected(selected);
    }
    if access.current {
        node.set_aria_current(AriaCurrent::True);
    }
    if let Some(live) = live_of(access.live) {
        node.set_live(live);
    }
    if let Some((position, _)) = access.position {
        node.set_position_in_set(position.saturating_sub(1));
    }
    if access.modal {
        node.set_modal();
    }
}

// Returns a node with its children, bounds, set size and label added.
fn dress(base: &Node, made: &Made) -> Node {
    let mut node = base.clone();
    if !made.children.is_empty() {
        node.set_children(made.children.clone());
    }
    if let Some(bounds) = made.bounds {
        node.set_bounds(bounds);
    }
    if let Some(set) = made.set {
        node.set_size_of_set(set);
    }
    if let Some(label) = made.label {
        node.set_labelled_by(vec![label]);
    }
    node
}

// Builds the live line node that carries spoken text.
fn announcer(text: &str, live: Live) -> Node {
    let mut node = Node::new(accesskit::Role::Label);
    if !text.is_empty() {
        node.set_value(text);
    }
    node.set_live(live_of(live).unwrap_or(accesskit::Live::Polite));
    node
}

// Maps a live setting to the reader's, none when it is off.
fn live_of(live: Live) -> Option<accesskit::Live> {
    match live {
        Live::Off => None,
        Live::Polite => Some(accesskit::Live::Polite),
        Live::Assertive => Some(accesskit::Live::Assertive),
    }
}

// Maps a role to the reader's role, making a masked text input a password field.
fn role_of(role: Role, masked: bool) -> accesskit::Role {
    use accesskit::Role as Kit;
    match role {
        Role::Window => Kit::Window,
        Role::Group => Kit::Group,
        Role::Region => Kit::Region,
        Role::Heading(_) => Kit::Heading,
        Role::Label => Kit::Label,
        Role::Button => Kit::Button,
        Role::Link => Kit::Link,
        Role::Toggle => Kit::Switch,
        Role::Checkbox => Kit::CheckBox,
        Role::Radio => Kit::RadioButton,
        Role::RadioGroup => Kit::RadioGroup,
        Role::Tab => Kit::Tab,
        Role::TabList => Kit::TabList,
        Role::TabPanel => Kit::TabPanel,
        Role::Slider => Kit::Slider,
        Role::TextInput if masked => Kit::PasswordInput,
        Role::TextInput => Kit::TextInput,
        Role::Combobox => Kit::ComboBox,
        Role::ListBox => Kit::ListBox,
        Role::Option => Kit::ListBoxOption,
        Role::Menu => Kit::Menu,
        Role::MenuItem => Kit::MenuItem,
        Role::Dialog => Kit::Dialog,
        Role::AlertDialog => Kit::AlertDialog,
        Role::Image => Kit::Image,
        Role::ProgressBar => Kit::ProgressIndicator,
        Role::Status => Kit::Status,
        Role::Alert => Kit::Alert,
        Role::List => Kit::List,
        Role::ListItem => Kit::ListItem,
        Role::Tooltip => Kit::Tooltip,
        Role::Separator => Kit::Splitter,
    }
}

// Tells whether a role takes its name from the words inside it.
pub(crate) fn covers(role: Role) -> bool {
    let named = [Role::Label, Role::Slider, Role::TextInput, Role::Image, Role::ProgressBar, Role::Tooltip];
    clickable(role) || matches!(role, Role::Heading(_) | Role::Separator) || named.contains(&role)
}

// Tells whether a role is a control the reader can click.
fn clickable(role: Role) -> bool {
    let controls = [Role::Button, Role::Link, Role::Toggle, Role::Checkbox, Role::Radio, Role::Tab];
    controls.contains(&role) || matches!(role, Role::Combobox | Role::Option | Role::MenuItem)
}

// ------------ Tests ------------
// The mapping and kept tree are checked by a stand-in reader with the adapter's rules.
// A never-shown window checks one adapter, focus-first requests from another thread, and letting go.

#[cfg(test)]
mod tests;
