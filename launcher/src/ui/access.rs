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
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Accessibility::UiaClientsAreListening;
use windows::Win32::UI::WindowsAndMessaging::{GetPropW, GetWindowTextW, IsWindow, IsWindowVisible};
use windows::core::{w, PCWSTR};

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

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use crate::event::Input;
    use crate::field::FieldLook;
    use crate::flush::tests::{scene, words};
    use crate::look::Style;
    use crate::scene::{NodeState, Property};
    use crate::stage::Stage;
    use crate::thread::seat;
    use crate::{Color, Px, Rect};

    use super::*;

    // ------------ Accessibility Tests ------------
    // The mapping and the kept tree against the flush's recording scene, each update checked by a stand-in reader. Then
    // a window never shown: one adapter, requests from another thread, and the adapter let go with its window.

    #[derive(Default)]
    struct Reader(HashMap<Key, Node>);

    impl Reader {
        fn apply(&mut self, update: TreeUpdate) -> Vec<Key> {
            let mut sent: Vec<Key> = update.nodes.iter().map(|(key, _)| *key).collect();
            self.0.extend(update.nodes);
            let (mut reached, mut walk) = (HashSet::new(), vec![ROOT]);
            while let Some(key) = walk.pop() {
                assert!(reached.insert(key), "{key:?} is a child twice");
                walk.extend(self.0.get(&key).unwrap_or_else(|| panic!("{key:?} is missing")).children());
            }
            self.0.retain(|key, _| reached.contains(key));
            assert!(sent.iter().all(|key| reached.contains(key)) && reached.contains(&update.focus));
            assert!(self.0.values().flat_map(|node| node.labelled_by()).all(|label| self.0.contains_key(label)));
            sent.sort();
            sent
        }

        fn step(&mut self, tree: &mut Tree, scene: &mut Scene, scale: f32) -> Vec<Key> {
            let sent = tree.refresh(scene, scale).map_or_else(Vec::new, |update| self.apply(update));
            assert_eq!(self.0, tree.whole().nodes.into_iter().collect::<HashMap<_, _>>());
            sent
        }
    }

    fn built(scene: &mut Scene, scale: f32) -> (Tree, Reader) {
        let (mut tree, mut reader) = (Tree::new("Peebify".to_string()), Reader::default());
        reader.apply(tree.whole());
        reader.step(&mut tree, scene, scale);
        (tree, reader)
    }

    fn owned(scene: &mut Scene, parent: NodeId, access: Access, input: Input) -> NodeId {
        let node = scene.add(parent, Content::Group);
        scene.set_access(node, access);
        scene.set_input(node, input);
        node
    }

    fn stop(disabled: bool) -> Input {
        Input { focus: Focus::Stop, hit: Hit::Box, disabled, ..Input::default() }
    }

    fn asked(action: accesskit::Action, node: NodeId, data: Option<ActionData>) -> ActionRequest {
        ActionRequest { action, target_tree: TreeId::ROOT, target_node: key(node), data }
    }

    #[test]
    fn every_role_maps_to_its_accesskit_role() {
        use accesskit::Role as Kit;
        let table = [
            (Role::Window, Kit::Window),
            (Role::Group, Kit::Group),
            (Role::Region, Kit::Region),
            (Role::Heading(2), Kit::Heading),
            (Role::Label, Kit::Label),
            (Role::Button, Kit::Button),
            (Role::Link, Kit::Link),
            (Role::Toggle, Kit::Switch),
            (Role::Checkbox, Kit::CheckBox),
            (Role::Radio, Kit::RadioButton),
            (Role::RadioGroup, Kit::RadioGroup),
            (Role::Tab, Kit::Tab),
            (Role::TabList, Kit::TabList),
            (Role::TabPanel, Kit::TabPanel),
            (Role::Slider, Kit::Slider),
            (Role::TextInput, Kit::TextInput),
            (Role::Combobox, Kit::ComboBox),
            (Role::ListBox, Kit::ListBox),
            (Role::Option, Kit::ListBoxOption),
            (Role::Menu, Kit::Menu),
            (Role::MenuItem, Kit::MenuItem),
            (Role::Dialog, Kit::Dialog),
            (Role::AlertDialog, Kit::AlertDialog),
            (Role::Image, Kit::Image),
            (Role::ProgressBar, Kit::ProgressIndicator),
            (Role::Status, Kit::Status),
            (Role::Alert, Kit::Alert),
            (Role::List, Kit::List),
            (Role::ListItem, Kit::ListItem),
            (Role::Tooltip, Kit::Tooltip),
            (Role::Separator, Kit::Splitter),
        ];
        assert_eq!(table.map(|(role, _)| role_of(role, false)), table.map(|(_, kit)| kit));
        assert_eq!(role_of(Role::TextInput, true), Kit::PasswordInput);
        assert!(covers(Role::Button) && covers(Role::Heading(1)) && !covers(Role::Dialog) && !clickable(Role::Image));
    }

    #[test]
    fn an_access_becomes_the_nodes_properties() {
        let (mut scene, _) = scene();
        let root = scene.root();
        let list = owned(&mut scene, root, Access::new(Role::ListBox, "Games"), Input::default());
        let mut pick = Access::new(Role::Option, "");
        (pick.selected, pick.position, pick.current) = (Some(true), Some((2, 3)), true);
        let item = owned(&mut scene, list, pick, stop(false));
        let mut sound = Access::new(Role::Toggle, "Sound");
        (sound.checked, sound.description) = (Some(true), Some("Plays".into()));
        let toggle = owned(&mut scene, root, sound, stop(false));
        let more = Access { expanded: Some(false), ..Access::new(Role::Button, "More") };
        let menu = owned(&mut scene, root, more, stop(false));
        let value = Some(Value::Number { now: 40.0, min: 0.0, max: 100.0, step: 5.0 });
        let slider = owned(&mut scene, root, Access { value, ..Access::new(Role::Slider, "Limit") }, stop(false));
        let title = scene.add(root, words("Settings"));
        let mut modal = Access::new(Role::Dialog, "");
        (modal.modal, modal.labelled_by, modal.live) = (true, Some(title), Live::Polite);
        let dialog = owned(&mut scene, root, modal, Input::default());
        let gone = owned(&mut scene, root, Access { hidden: true, ..Access::new(Role::Button, "Gone") }, stop(false));
        let off = owned(&mut scene, root, Access::new(Role::Heading(2), "Repair"), stop(true));
        let (Content::Text(text), white) = (words(""), Color { r: 255, g: 255, b: 255, a: 1.0 }) else { panic!() };
        let (placeholder, placeholder_color, caret, selection) = ("Password".to_string(), white, white, white);
        let (mask, max_len, digits, hidden) = (true, None, false, false);
        let look = FieldLook { text, placeholder, placeholder_color, caret, selection, mask, max_len, digits, hidden };
        let secret = scene.add(root, Content::Field(look));
        scene.set_access(secret, Access::new(Role::TextInput, "Password"));
        let (_, Reader(nodes)) = built(&mut scene, 1.0);
        let (picked, item, list) = (key(item), &nodes[&key(item)], &nodes[&key(list)]);
        assert_eq!((list.children(), list.size_of_set()), (&[picked][..], Some(3)));
        let picked = (item.role(), item.is_selected(), item.position_in_set(), item.aria_current(), item.label());
        assert_eq!(picked, (accesskit::Role::ListBoxOption, Some(true), Some(1), Some(AriaCurrent::True), None));
        let toggle = &nodes[&key(toggle)];
        let toggled = (toggle.toggled(), toggle.description(), toggle.label());
        assert_eq!(toggled, (Some(Toggled::True), Some("Plays"), Some("Sound")));
        assert!(toggle.supports_action(accesskit::Action::Focus) && toggle.supports_action(accesskit::Action::Click));
        let menu = &nodes[&key(menu)];
        assert_eq!(menu.is_expanded(), Some(false));
        assert!(menu.supports_action(accesskit::Action::Expand) && menu.supports_action(accesskit::Action::Collapse));
        let slider = &nodes[&key(slider)];
        let range = (slider.numeric_value(), slider.min_numeric_value(), slider.max_numeric_value());
        assert_eq!((range, slider.numeric_value_step()), ((Some(40.0), Some(0.0), Some(100.0)), Some(5.0)));
        let moves = [accesskit::Action::Increment, accesskit::Action::Decrement, accesskit::Action::SetValue];
        assert!(moves.into_iter().all(|action| slider.supports_action(action)));
        let dialog = &nodes[&key(dialog)];
        assert_eq!((dialog.is_modal(), dialog.labelled_by()), (true, &[key(title)][..]));
        assert_eq!((dialog.live(), dialog.label()), (Some(accesskit::Live::Polite), None));
        assert_eq!((nodes[&key(title)].value(), nodes.contains_key(&key(gone))), (Some("Settings"), false));
        let off = &nodes[&key(off)];
        assert!(off.is_disabled() && !off.supports_action(accesskit::Action::Focus) && off.level() == Some(2));
        let secret = &nodes[&key(secret)];
        let field = (secret.role(), secret.placeholder(), secret.value());
        assert_eq!(field, (accesskit::Role::PasswordInput, Some("Password"), Some("")));
    }

    #[test]
    fn the_tree_is_built_from_the_scene_with_groups_passed_through_and_controls_named_by_their_words() {
        let (mut scene, _) = scene();
        let root = scene.root();
        let panel = scene.add(root, Content::Group);
        let heading = scene.add(panel, words("Library"));
        scene.set_access(heading, Access::new(Role::Heading(1), ""));
        let play = owned(&mut scene, panel, Access::new(Role::Button, ""), stop(false));
        let icon = owned(&mut scene, play, Access::new(Role::Image, "Start"), Input::default());
        let muted = scene.add(icon, words("ignored"));
        let caption = scene.add(play, words("Genshin Impact"));
        let gone = scene.add(root, Content::Group);
        scene.set_style(gone, Style { display: Display::None, ..Style::default() });
        let unseen = scene.add(gone, words("Gone"));
        let ready = scene.add(root, words("Ready"));
        let (mut tree, mut reader) = built(&mut scene, 1.0);
        let nodes = &reader.0;
        assert_eq!(nodes[&ROOT].children(), [key(heading), key(play), key(ready), ANNOUNCER]);
        assert_eq!((nodes[&ROOT].label(), nodes.len()), (Some("Peebify"), 5));
        assert_eq!((nodes[&key(heading)].label(), nodes[&key(heading)].level()), (Some("Library"), Some(1)));
        assert_eq!((nodes[&key(play)].label(), nodes[&key(play)].children()), (Some("Start Genshin Impact"), &[][..]));
        assert_eq!(nodes[&key(ready)].value(), Some("Ready"));
        assert!([panel, icon, muted, caption, gone, unseen].iter().all(|id| !nodes.contains_key(&key(*id))));
        tree.whole = true;
        assert_eq!(reader.step(&mut tree, &mut scene, 1.0).len(), 5);
        assert!(tree.refresh(&mut scene, 1.0).is_none());
    }

    #[test]
    fn only_access_marked_changes_and_the_scenes_shape_are_sent() {
        let (mut scene, _) = scene();
        let root = scene.root();
        let panel = scene.add(root, Content::Group);
        let status = scene.add(panel, words("Ready"));
        scene.set_rect(status, Rect { x: 0.0, y: 0.0, w: 100.0, h: 20.0 });
        let play = owned(&mut scene, panel, Access::new(Role::Button, "Play"), stop(false));
        let (mut tree, mut reader) = built(&mut scene, 1.0);
        assert!([root, panel, status, play].iter().all(|id| !scene.dirty(*id).contains(Dirty::ACCESS)));
        scene.set(play, Property::Opacity, 0.4);
        assert!(reader.step(&mut tree, &mut scene, 1.0).is_empty());
        scene.set_state(play, NodeState { hovered: true, ..NodeState::default() });
        assert!(scene.dirty(play).contains(Dirty::ACCESS));
        assert!(reader.step(&mut tree, &mut scene, 1.0).is_empty() && !scene.dirty(play).contains(Dirty::ACCESS));
        scene.set_content(status, words("Downloading"));
        assert_eq!(reader.step(&mut tree, &mut scene, 1.0), [key(status)]);
        let added = scene.add(panel, words("Paused"));
        assert_eq!(reader.step(&mut tree, &mut scene, 1.0), [ROOT, key(added)]);
        scene.remove(added);
        assert_eq!(reader.step(&mut tree, &mut scene, 1.0), [ROOT]);
        scene.set_input(play, stop(true));
        assert_eq!(reader.step(&mut tree, &mut scene, 1.0), [key(play)]);
    }

    #[test]
    fn bounds_are_the_resting_world_rectangle_in_physical_px() {
        let (mut scene, _) = scene();
        let frame = scene.add(scene.root(), Content::Group);
        scene.set_rect(frame, Rect { x: 10.0, y: 20.0, w: 300.0, h: 200.0 });
        let play = owned(&mut scene, frame, Access::new(Role::Button, "Play"), stop(false));
        scene.set_rect(play, Rect { x: 6.0, y: 4.0, w: 100.0, h: 40.0 });
        let flat = owned(&mut scene, frame, Access::new(Role::Status, "Idle"), Input::default());
        let (mut tree, mut reader) = built(&mut scene, 1.5);
        let rect = |x0, y0, x1, y1| Some(accesskit::Rect { x0, y0, x1, y1 });
        let bounds = |reader: &Reader| reader.0[&key(play)].bounds();
        assert_eq!((bounds(&reader), reader.0[&key(flat)].bounds()), (rect(24.0, 36.0, 174.0, 96.0), None));
        scene.set(play, Property::OffsetX, 20.0);
        assert_eq!(reader.step(&mut tree, &mut scene, 1.5), [key(play)]);
        assert_eq!(bounds(&reader), rect(54.0, 36.0, 204.0, 96.0));
        scene.set(frame, Property::Scale, 2.0);
        assert_eq!(reader.step(&mut tree, &mut scene, 1.5), [key(play)]);
        assert_eq!(bounds(&reader), rect(-132.0, -108.0, 168.0, 12.0));
        assert!(reader.step(&mut tree, &mut scene, 1.5).is_empty());
        assert_eq!(reader.step(&mut tree, &mut scene, 1.0), [key(play)]);
        assert_eq!(bounds(&reader), rect(-88.0, -72.0, 112.0, 8.0));
    }

    #[test]
    fn requests_route_focus_first_and_a_disabled_node_refuses_all_but_scrolling() {
        use accesskit::Action as Kit;
        let (mut scene, _) = scene();
        let root = scene.root();
        let play = owned(&mut scene, root, Access::new(Role::Button, "Play"), stop(false));
        let off = owned(&mut scene, root, Access::new(Role::Button, "Repair"), stop(true));
        let still = owned(&mut scene, root, Access::new(Role::Status, "Idle"), Input::default());
        let value = Some(Value::Number { now: 1.0, min: 0.0, max: 2.0, step: 1.0 });
        let speed = owned(&mut scene, root, Access { value, ..Access::new(Role::Slider, "Speed") }, stop(false));
        let removed = owned(&mut scene, root, Access::new(Role::Button, "Old"), stop(false));
        scene.remove(removed);
        let typed = |text: &str| Some(ActionData::Value(text.into()));
        let mut requests = vec![asked(Kit::Click, play, None), asked(Kit::Focus, play, None)];
        requests.extend([asked(Kit::Focus, off, None), asked(Kit::Click, off, None)]);
        requests.extend([asked(Kit::ScrollIntoView, off, None), asked(Kit::Increment, speed, None)]);
        requests.extend([asked(Kit::SetValue, speed, typed(" 42 ")), asked(Kit::SetValue, speed, typed("fast"))]);
        requests.extend([asked(Kit::SetValue, speed, typed("NaN")), asked(Kit::Focus, still, None)]);
        requests.extend([asked(Kit::Click, removed, None), asked(Kit::Click, play, None)]);
        requests.last_mut().unwrap().target_node = ANNOUNCER;
        let wanted = ordered(requests);
        assert_eq!(&wanted[..3], [(play, Action::Focus), (off, Action::Focus), (still, Action::Focus)]);
        let routed = [(play, Action::Focus), (play, Action::Click), (off, Action::ScrollIntoView)]
            .into_iter()
            .chain([(speed, Action::Increment), (speed, Action::SetValue(42.0))])
            .map(|(node, action)| Event::Access { node, action });
        assert_eq!(route(&mut scene, &wanted), routed.collect::<Vec<_>>());
    }

    #[test]
    fn spoken_words_go_through_the_live_line_and_the_same_words_twice_are_cleared_first() {
        let mut tree = Tree::new(String::new());
        let line = |updates: Vec<TreeUpdate>| -> Vec<_> {
            assert!(updates.iter().all(|update| update.nodes.len() == 1 && update.nodes[0].0 == ANNOUNCER));
            let said = |node: &Node| (node.value().map(str::to_string), node.live(), node.bounds());
            updates.iter().map(|update| said(&update.nodes[0].1)).collect()
        };
        let (saved, polite) = (Some("Saved".to_string()), Some(accesskit::Live::Polite));
        assert_eq!(line(tree.speak("Saved", Live::Polite)), [(saved.clone(), polite, Some(DOT))]);
        let assertive = Some(accesskit::Live::Assertive);
        let again = line(tree.speak("Saved", Live::Assertive));
        assert_eq!(again, [(None, assertive, Some(DOT)), (saved, assertive, Some(DOT))]);
        assert!(tree.speak("Hush", Live::Off).is_empty());
        assert_eq!(tree.kept[&ANNOUNCER].base.value(), Some("Saved"));
    }

    #[derive(Default)]
    struct Heard(Vec<Event>);

    #[test]
    fn a_readers_requests_cross_threads_into_the_views_focus_first_and_the_adapter_goes_with_its_window() {
        let running = seat::started();
        let name = format!("peebify-ui-test-{}-access", std::process::id());
        let (window, (play, off), tell, poster) = seat::ask(&running, move |ui| {
            let heard = |ui: &mut Ui, _, event| {
                if let WindowEvent::Input(event) = event {
                    ui.slot::<Heard>().0.push(event);
                }
            };
            let window = surface::open_overlay(ui, &name, Px { x: 0, y: 0, w: 64, h: 64 }, heard).unwrap();
            install(ui, window);
            install(ui, window);
            assert!(!unsafe { GetPropW(HWND(window::hwnd(ui, window).unwrap() as _), PROP) }.0.is_null());
            assert_eq!(ui.slot::<Bridges>().0.len(), 1);
            let whole = find(ui, window).unwrap().tree.borrow().whole();
            let root = whole.nodes.iter().find(|(key, _)| *key == ROOT).and_then(|(_, root)| root.label());
            assert_eq!((whole.nodes.len(), root), (2, Some(&*name)));
            let scene = Stage::of(ui).scene(window).unwrap();
            let root = scene.root();
            let play = owned(scene, root, Access::new(Role::Button, "Play"), stop(false));
            let off = owned(scene, root, Access::new(Role::Button, "Repair"), stop(true));
            let (tell, asked) = mpsc::channel();
            find(ui, window).unwrap().asked = asked;
            (window, (play, off), tell, ui.poster())
        });
        let ((release, held), (entered, wedged)) = (mpsc::channel::<()>(), mpsc::channel::<()>());
        running.poster().post(move |_| {
            entered.send(()).unwrap();
            let _ = held.recv();
        });
        wedged.recv_timeout(Duration::from_secs(10)).unwrap();
        let mut forward = Forward { tell, poster, window };
        for (action, node) in [(accesskit::Action::Click, play), (accesskit::Action::Focus, play)] {
            forward.do_action(asked(action, node, None));
        }
        forward.do_action(asked(accesskit::Action::Focus, off, None));
        release.send(()).unwrap();
        let mut delivered = Vec::new();
        for _ in 0..50 {
            delivered.extend(seat::ask(&running, |ui| std::mem::take(&mut ui.slot::<Heard>().0)));
        }
        let [focused, clicked] = [Action::Focus, Action::Click].map(|action| Event::Access { node: play, action });
        assert_eq!(delivered, [focused, clicked, Event::Focus { node: Some(play), keyboard: true }]);
        seat::ask(&running, move |ui| surface::close(ui, window));
        assert_eq!(seat::ask(&running, |ui| ui.slot::<Bridges>().0.len()), 0);
        assert!(running.stop(Duration::from_secs(10)));
    }
}
