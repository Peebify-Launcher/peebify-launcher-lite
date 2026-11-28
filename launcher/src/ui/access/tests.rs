// ------------ Accessibility Tests ------------
// The mapping and the kept tree against the flush's recording scene, each update checked by a stand-in reader.
// Then a window never shown: one adapter, requests from another thread, and the adapter let go with its window.

use std::time::Duration;

use super::*;
use crate::event::Input;
use crate::field::FieldLook;
use crate::flush::tests::{scene, words};
use crate::look::Style;
use crate::scene::{NodeState, Property};
use crate::stage::Stage;
use crate::thread::seat;
use crate::{Color, Px, Rect};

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
