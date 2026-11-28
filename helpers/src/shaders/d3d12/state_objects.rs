// ------------ Ray Tracing State Objects ------------
// A state object the game made or grew: its kind and subobjects in order, root signatures and libraries as keys, a
// collection or the object it grew from kept whole inside it, and an association naming its subobject by place.

use super::super::pack::Key;
use super::{Reader, Writer, MAX_NESTING};

pub(super) const NO_TEXT: u32 = u32::MAX;

pub mod state {
    pub const COLLECTION: u32 = 0;
    pub const RAYTRACING_PIPELINE: u32 = 3;
    pub const CONFIG: u32 = 0;
    pub const GLOBAL_ROOT_SIGNATURE: u32 = 1;
    pub const LOCAL_ROOT_SIGNATURE: u32 = 2;
    pub const NODE_MASK: u32 = 3;
    pub const DXIL_LIBRARY: u32 = 5;
    pub const EXISTING_COLLECTION: u32 = 6;
    pub const ASSOCIATION: u32 = 7;
    pub const DXIL_ASSOCIATION: u32 = 8;
    pub const SHADER_CONFIG: u32 = 9;
    pub const PIPELINE_CONFIG: u32 = 10;
    pub const HIT_GROUP: u32 = 11;
    pub const PIPELINE_CONFIG1: u32 = 12;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Export {
    pub name: String,
    pub rename: Option<String>,
    pub flags: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HitGroup {
    pub kind: u32,
    pub export: String,
    pub any_hit: Option<String>,
    pub closest_hit: Option<String>,
    pub intersection: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Subobject {
    Config(u32),
    GlobalRoot(Key),
    LocalRoot(Key),
    NodeMask(u32),
    Library { dxil: Key, exports: Vec<Export> },
    Collection { collection: Box<StateObject>, exports: Vec<Export> },
    Association { subobject: u32, exports: Vec<String> },
    DxilAssociation { subobject: String, exports: Vec<String> },
    ShaderConfig { payload: u32, attributes: u32 },
    PipelineConfig(u32),
    HitGroup(HitGroup),
    PipelineConfig1 { depth: u32, flags: u32 },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StateObject {
    pub kind: u32,
    pub grows: Option<Box<StateObject>>,
    pub subobjects: Vec<Subobject>,
}

// Writes a list of exports with their names, renames and flags.
fn write_exports(w: &mut Writer, exports: &[Export]) {
    w.u32(exports.len() as u32);
    for export in exports {
        w.text(Some(&export.name));
        w.text(export.rename.as_deref());
        w.u32(export.flags);
    }
}

// Writes a list of export names after their count.
fn write_names(w: &mut Writer, names: &[String]) {
    w.u32(names.len() as u32);
    for name in names {
        w.text(Some(name));
    }
}

// Reads a list of exports, or none when any is malformed.
fn read_exports(r: &mut Reader) -> Option<Vec<Export>> {
    (0..r.count()?).map(|_| Some(Export { name: r.name()?, rename: r.text()?, flags: r.u32()? })).collect()
}

// Reads a list of export names, or none when any is malformed.
fn read_names(r: &mut Reader) -> Option<Vec<String>> {
    (0..r.count()?).map(|_| r.name()).collect()
}

impl StateObject {
    // Returns how deeply collections and grown-from objects are nested inside this one.
    pub fn nesting(&self) -> usize {
        let taken = self.subobjects.iter().filter_map(|subobject| match subobject {
            Subobject::Collection { collection, .. } => Some(collection.nesting() + 1),
            _ => None,
        });
        self.grows.iter().map(|grows| grows.nesting() + 1).chain(taken).max().unwrap_or(0)
    }

    // Returns every root signature and library key the state object uses, nested ones included.
    pub fn keys(&self) -> Vec<Key> {
        let mut out = Vec::new();
        self.gather_keys(&mut out, false);
        out
    }

    // Returns only the root signature keys the state object uses, nested ones included.
    pub fn roots(&self) -> Vec<Key> {
        let mut out = Vec::new();
        self.gather_keys(&mut out, true);
        out
    }

    // Collects keys from this object and everything nested in it, optionally roots only.
    fn gather_keys(&self, out: &mut Vec<Key>, roots_only: bool) {
        if let Some(grows) = &self.grows {
            grows.gather_keys(out, roots_only);
        }
        for subobject in &self.subobjects {
            match subobject {
                Subobject::GlobalRoot(key) | Subobject::LocalRoot(key) => out.push(*key),
                Subobject::Library { dxil, .. } if !roots_only => out.push(*dxil),
                Subobject::Collection { collection, .. } => collection.gather_keys(out, roots_only),
                _ => {}
            }
        }
    }

    // Writes the state object as a record.
    pub fn encode(&self) -> Vec<u8> {
        let mut w = Writer(Vec::with_capacity(256));
        self.write(&mut w);
        w.0
    }

    // Writes the kind, the grown-from object and each subobject in order.
    fn write(&self, w: &mut Writer) {
        w.u32(self.kind);
        match &self.grows {
            Some(grows) => {
                w.u32(1);
                grows.write(w);
            }
            None => w.u32(0),
        }
        w.u32(self.subobjects.len() as u32);
        for subobject in &self.subobjects {
            match subobject {
                Subobject::Config(flags) => {
                    w.u32(state::CONFIG);
                    w.u32(*flags);
                }
                Subobject::GlobalRoot(key) => {
                    w.u32(state::GLOBAL_ROOT_SIGNATURE);
                    w.bytes(key);
                }
                Subobject::LocalRoot(key) => {
                    w.u32(state::LOCAL_ROOT_SIGNATURE);
                    w.bytes(key);
                }
                Subobject::NodeMask(mask) => {
                    w.u32(state::NODE_MASK);
                    w.u32(*mask);
                }
                Subobject::Library { dxil, exports } => {
                    w.u32(state::DXIL_LIBRARY);
                    w.bytes(dxil);
                    write_exports(w, exports);
                }
                Subobject::Collection { collection, exports } => {
                    w.u32(state::EXISTING_COLLECTION);
                    collection.write(w);
                    write_exports(w, exports);
                }
                Subobject::Association { subobject, exports } => {
                    w.u32(state::ASSOCIATION);
                    w.u32(*subobject);
                    write_names(w, exports);
                }
                Subobject::DxilAssociation { subobject, exports } => {
                    w.u32(state::DXIL_ASSOCIATION);
                    w.text(Some(subobject));
                    write_names(w, exports);
                }
                Subobject::ShaderConfig { payload, attributes } => {
                    w.u32(state::SHADER_CONFIG);
                    w.u32(*payload);
                    w.u32(*attributes);
                }
                Subobject::PipelineConfig(depth) => {
                    w.u32(state::PIPELINE_CONFIG);
                    w.u32(*depth);
                }
                Subobject::HitGroup(group) => {
                    w.u32(state::HIT_GROUP);
                    w.u32(group.kind);
                    w.text(Some(&group.export));
                    for import in [&group.any_hit, &group.closest_hit, &group.intersection] {
                        w.text(import.as_deref());
                    }
                }
                Subobject::PipelineConfig1 { depth, flags } => {
                    w.u32(state::PIPELINE_CONFIG1);
                    w.u32(*depth);
                    w.u32(*flags);
                }
            }
        }
    }

    // Reads a state object record, or none when it is malformed or has bytes left over.
    pub fn decode(bytes: &[u8]) -> Option<StateObject> {
        let mut r = Reader(bytes);
        let object = StateObject::read(&mut r, 0)?;
        r.0.is_empty().then_some(object)
    }

    // Reads one state object, refusing deep nesting, unknown kinds and associations pointing outside.
    fn read(r: &mut Reader, depth: usize) -> Option<StateObject> {
        if depth > MAX_NESTING {
            return None;
        }
        let kind = r.u32()?;
        if !matches!(kind, state::COLLECTION | state::RAYTRACING_PIPELINE) {
            return None;
        }
        let grows = match r.u32()? {
            0 => None,
            1 => Some(Box::new(StateObject::read(r, depth + 1)?)),
            _ => return None,
        };
        let count = r.count()?;
        let mut subobjects = Vec::with_capacity(count);
        for _ in 0..count {
            subobjects.push(match r.u32()? {
                state::CONFIG => Subobject::Config(r.u32()?),
                state::GLOBAL_ROOT_SIGNATURE => Subobject::GlobalRoot(r.key()?),
                state::LOCAL_ROOT_SIGNATURE => Subobject::LocalRoot(r.key()?),
                state::NODE_MASK => Subobject::NodeMask(r.u32()?),
                state::DXIL_LIBRARY => Subobject::Library { dxil: r.key()?, exports: read_exports(r)? },
                state::EXISTING_COLLECTION => Subobject::Collection {
                    collection: Box::new(StateObject::read(r, depth + 1)?),
                    exports: read_exports(r)?,
                },
                state::ASSOCIATION => Subobject::Association { subobject: r.u32()?, exports: read_names(r)? },
                state::DXIL_ASSOCIATION => Subobject::DxilAssociation { subobject: r.name()?, exports: read_names(r)? },
                state::SHADER_CONFIG => Subobject::ShaderConfig { payload: r.u32()?, attributes: r.u32()? },
                state::PIPELINE_CONFIG => Subobject::PipelineConfig(r.u32()?),
                state::HIT_GROUP => Subobject::HitGroup(HitGroup {
                    kind: r.u32()?,
                    export: r.name()?,
                    any_hit: r.text()?,
                    closest_hit: r.text()?,
                    intersection: r.text()?,
                }),
                state::PIPELINE_CONFIG1 => Subobject::PipelineConfig1 { depth: r.u32()?, flags: r.u32()? },
                _ => return None,
            });
        }
        let points_inside = |subobject: &Subobject| match subobject {
            Subobject::Association { subobject, .. } => (*subobject as usize) < count,
            _ => true,
        };
        subobjects.iter().all(points_inside).then_some(StateObject { kind, grows, subobjects })
    }
}
