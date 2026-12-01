// ------------ Events ------------
// What a node takes and tells: its input role, state looks and accessibility, the keys and phases input is made
// of, the ids the kit hands out, and every event a window gives its views.

use std::path::PathBuf;
use std::time::Instant;

use crate::Rect;
use crate::look::Content;
use crate::scene::NodeId;
use crate::video::VideoState;

// ------------ Input Roles ------------
// How a node takes the pointer and the keyboard, and the looks it lerps to while hovered or pressed.
// An inert node is refused like a disabled one but still shows hover, so a disabled button can say why.

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Input {
    pub hit: Hit,
    pub focus: Focus,
    pub cursor: Cursor,
    pub disabled: bool,
    pub drag: bool,
    pub inert: bool,
}

impl Input {
    // Tells whether the node refuses press, focus and actions, being disabled or inert.
    pub fn refused(&self) -> bool {
        self.disabled || self.inert
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Hit {
    None,
    Box,
    #[default]
    Children,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Focus {
    #[default]
    None,
    Stop,
    Group,
    Item,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Cursor {
    #[default]
    Default,
    Pointer,
    Text,
    Crosshair,
    NotAllowed,
    Grab,
    Grabbing,
    Wait,
    ZoomIn,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct States {
    pub hover: Option<Content>,
    pub press: Option<Content>,
    pub press_scale: Option<f32>,
    pub ms: u32,
}

// ------------ Keys And Phases ------------
// One key as Windows gives it, with the modifier keys held, and the phases of a drag.

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Mods {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub win: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Key {
    pub vk: u16,
    pub scan: u16,
    pub down: bool,
    pub repeat: bool,
    pub system: bool,
    pub mods: Mods,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Start,
    Move,
    End,
    Cancel,
}

// ------------ Accessibility ------------
// What a screen reader is told about a node: its role, name, value and states, and what it may ask the node to do.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Window,
    Group,
    Region,
    Heading(u8),
    Label,
    Button,
    Link,
    Toggle,
    Checkbox,
    Radio,
    RadioGroup,
    Tab,
    TabList,
    TabPanel,
    Slider,
    TextInput,
    Combobox,
    ListBox,
    Option,
    Menu,
    MenuItem,
    Dialog,
    AlertDialog,
    Image,
    ProgressBar,
    Status,
    Alert,
    List,
    ListItem,
    Tooltip,
    Separator,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Text(String),
    Number { now: f64, min: f64, max: f64, step: f64 },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Action {
    Click,
    Focus,
    Increment,
    Decrement,
    SetValue(f64),
    ScrollIntoView,
    Expand,
    Collapse,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Live {
    #[default]
    Off,
    Polite,
    Assertive,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Access {
    pub role: Role,
    pub name: String,
    pub description: Option<String>,
    pub value: Option<Value>,
    pub checked: Option<bool>,
    pub expanded: Option<bool>,
    pub selected: Option<bool>,
    pub current: bool,
    pub live: Live,
    pub position: Option<(usize, usize)>,
    pub hidden: bool,
    pub modal: bool,
    pub labelled_by: Option<NodeId>,
}

impl Access {
    // Makes a screen reader entry with this role and name and every other state unset.
    pub fn new(role: Role, name: &str) -> Access {
        Access {
            role,
            name: name.to_string(),
            description: None,
            value: None,
            checked: None,
            expanded: None,
            selected: None,
            current: false,
            live: Live::Off,
            position: None,
            hidden: false,
            modal: false,
            labelled_by: None,
        }
    }
}

// ------------ Ids ------------
// The handles the kit gives for a video, a player, a layer and a focus trap. The neutral id is zero.

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct VideoId(pub u32);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct PlayerId(pub u32);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct LayerId(pub u32);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct TrapId(pub u32);

// ------------ What A Window Tells ------------
// Every event a window gives its views. `Timer` and `Frame` are raised by the views' own turn, the rest by the kit.

#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    Hover { node: NodeId, on: bool },
    Press { node: NodeId, on: bool },
    Click { node: NodeId, count: u8, mods: Mods },
    Context { node: NodeId, x: f32, y: f32 },
    Drag { node: NodeId, phase: Phase, x: f32, y: f32 },
    Wheel { node: NodeId, dy: f32, dx: f32 },
    Key(Key),
    Char(char),
    Focus { node: Option<NodeId>, keyboard: bool },
    Edited { node: NodeId },
    Submit { node: NodeId },
    Dismiss(LayerId),
    Files { over: bool, paths: Vec<PathBuf>, x: f32, y: f32 },
    Rows { node: NodeId, first: usize, last: usize },
    Sized { node: NodeId, rect: Rect },
    Image { node: NodeId, ok: bool },
    Video { video: VideoId, state: VideoState },
    Access { node: NodeId, action: Action },
    Timer(u32),
    Frame(Instant),
}
