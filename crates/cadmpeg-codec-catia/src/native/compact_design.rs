// SPDX-License-Identifier: Apache-2.0
//! Compact-form design records of the part graph: sketches and their
//! geometry, scalar value records, and the operands of extrusions
//! (`catia.md` §7.3.3).

use std::collections::{BTreeMap, HashMap};

use cadmpeg_core::decode::{DecodeContext, View};
use cadmpeg_core::CodecError;
use cadmpeg_ir::math::{Point3, Vector3};

use super::entity_record::CatiaEntityRecord;
use super::feature_tree::{field_token, object_payload, token_entry};
use super::paired_records::PairedRecords;
use super::{CatiaCatalog, CatiaEntitySuffixPayload, CatiaNative, CatiaObjectRecord};
use crate::decode::ModelingGraphScope;
use crate::sketch::record::SketchFrame;

const SKETCH_CLASS: &str = "PRTSketch";
const POINT_CLASS: &str = "2DPoint";
const LINE_CLASS: &str = "2DLine";
const CIRCLE_CLASS: &str = "2DCircle";
const ELLIPSE_CLASS: &str = "2DEllipse";

/// Angle in radians below which an arc's sweep is a full turn or none.
const FULL_TURN_SLACK: f64 = 1e-12;

/// The limit type of a length.
pub(crate) const LENGTH_LIMIT: u32 = 1;

/// The design records one part graph stores in the compact form.
#[derive(Debug, Default)]
pub(crate) struct CompactDesign {
    /// Byte offset of the part graph, the key of its identities.
    pub(crate) graph_offset: u64,
    /// Sketches by the entity of their `PRTSketch` record.
    pub(crate) sketches: BTreeMap<u32, Sketch>,
    /// Scalar value records by entity.
    pub(crate) values: BTreeMap<u32, Value>,
    /// Extrusion operands by the entity of the `Pad` or `Pocket` record.
    pub(crate) extrudes: BTreeMap<u32, Extrude>,
    /// Dress-up sizes by the entity of the feature record.
    pub(crate) sizes: BTreeMap<u32, Sizes>,
    /// The owner each record's head names, by entity.
    pub(crate) owners: HashMap<u32, u32>,
}

/// One sketch: its owner, its plane, and its geometry.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Sketch {
    /// The `7C09` record of the sketch.
    pub(crate) object_record: String,
    /// The entity the record's head names as owner.
    pub(crate) owner: u32,
    pub(crate) frame: Option<SketchFrame>,
    /// Geometry records in entity order.
    pub(crate) entities: Vec<Entity>,
    /// Geometry records whose data block is absent or has another form.
    pub(crate) unread: u32,
}

/// One geometry record of a sketch.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Entity {
    /// The entity of the geometry record.
    pub(crate) id: u32,
    pub(crate) object_record: String,
    pub(crate) geometry: Geometry,
    /// The point records at the curve's start, end, and center.
    pub(crate) start: Option<u32>,
    pub(crate) end: Option<u32>,
    pub(crate) center: Option<u32>,
}

/// Stored sketch geometry, in sketch coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Geometry {
    Point([f64; 2]),
    Line {
        start: [f64; 2],
        end: [f64; 2],
    },
    Circle {
        center: [f64; 2],
        radius: f64,
    },
    /// Counterclockwise from `start` by `sweep`, both in radians.
    Arc {
        center: [f64; 2],
        radius: f64,
        start: f64,
        sweep: f64,
    },
    /// A full ellipse whose first radius lies along the sketch's first axis.
    Ellipse {
        center: [f64; 2],
        radii: [f64; 2],
    },
}

/// The quantity a value record's class names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Quantity {
    /// Millimetres.
    Length,
    /// Degrees.
    Angle,
    Real,
}

/// One scalar value record.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Value {
    pub(crate) object_record: String,
    pub(crate) quantity: Quantity,
    /// The field of the owner that the record fills.
    pub(crate) role: String,
    pub(crate) scalar: f64,
    /// The entity the record's head names as owner.
    pub(crate) owner: Option<u32>,
}

/// One limit of an extrusion.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Limit {
    /// The stored limit type; `1` is a length.
    pub(crate) kind: u32,
    /// The entity of the limit's length record.
    pub(crate) length: Option<u32>,
}

/// The operands of one `Pad` or `Pocket`.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Extrude {
    /// The entity of the profile sketch.
    pub(crate) profile: Option<u32>,
    /// The material lies against the sketch normal.
    pub(crate) reversed: Option<bool>,
    /// The axis names the support of the sketch's plane, not the profile.
    pub(crate) along_support: bool,
    /// The limit along the direction.
    pub(crate) first: Option<Limit>,
    /// The limit against the direction.
    pub(crate) second: Option<Limit>,
}

/// The size value records of one dress-up feature or hole.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Sizes {
    /// `EdgeFillet`: the radius record of each ribbon.
    pub(crate) radii: Vec<u32>,
    /// `Draft`: the angle record.
    pub(crate) angle: Option<u32>,
    /// `Hole`: the diameter record.
    pub(crate) diameter: Option<u32>,
    /// `Hole`: the depth record of its limit.
    pub(crate) depth: Option<u32>,
    /// `Shell`: the inside thickness record.
    pub(crate) inside: Option<u32>,
    /// `Shell`: the outside thickness record.
    pub(crate) outside: Option<u32>,
}

struct Node<'a> {
    entity: &'a CatiaEntityRecord,
    object: &'a CatiaObjectRecord,
    class: Option<&'a str>,
    owner: Option<u32>,
    payload: &'a [u8],
}

struct Graph<'a> {
    catalog: &'a CatiaCatalog,
    nodes: BTreeMap<u32, Node<'a>>,
}

/// Read the compact design records of the one graph in `scope` that holds a
/// part root.
pub(crate) fn read(
    ctx: &DecodeContext<'_>,
    bytes: &[u8],
    native: &CatiaNative,
    scope: &ModelingGraphScope,
) -> Result<Option<CompactDesign>, CodecError> {
    let mut roots = native.feature_containers.iter().filter(|container| {
        scope.contains(&container.object_graph) && container.class.name == "MechanicalPart"
    });
    let (Some(root), None) = (roots.next(), roots.next()) else {
        return Ok(None);
    };
    let Some(graph) = native
        .object_graphs
        .iter()
        .find(|graph| graph.id == root.object_graph)
    else {
        return Ok(None);
    };
    let Some(catalog) = graph.catalog.as_deref().and_then(|id| {
        native
            .catalogs
            .iter()
            .find(|catalog| catalog.id.as_str() == id)
    }) else {
        return Ok(None);
    };
    let objects = graph.records.iter().collect::<Vec<_>>();
    let pairs = PairedRecords::new(&native.entity_records, &objects);
    let mut nodes = BTreeMap::new();
    for record in &graph.records {
        let Some(entity_id) = record.entity_id() else {
            continue;
        };
        let Some((entity, object)) = pairs.pair(&graph.id, entity_id) else {
            continue;
        };
        ctx.charge_entities(1, "index a CATIA compact design record")?;
        nodes.insert(
            entity_id,
            Node {
                entity,
                object,
                class: entity
                    .compact_class
                    .as_ref()
                    .map(|class| class.name.as_str()),
                owner: head_owner(bytes, object),
                payload: object_payload(bytes, object).unwrap_or(&[]),
            },
        );
    }
    let graph = Graph { catalog, nodes };
    let mut design = CompactDesign {
        graph_offset: native
            .object_graphs
            .iter()
            .find(|candidate| candidate.id == root.object_graph)
            .map_or(0, |graph| graph.byte_offset),
        ..CompactDesign::default()
    };
    for (&id, node) in &graph.nodes {
        if let Some(owner) = node.owner {
            design.owners.insert(id, owner);
        }
        if let Some(value) = graph.value(node) {
            design.values.insert(id, value);
        }
    }
    for (&id, node) in &graph.nodes {
        match node.class {
            Some(SKETCH_CLASS) => {
                if let Some(owner) = node.owner {
                    design
                        .sketches
                        .insert(id, graph.sketch(ctx, id, node, owner)?);
                }
            }
            Some("Pad" | "Pocket") => {
                design.extrudes.insert(id, graph.extrude(node));
            }
            Some("EdgeFillet" | "Draft" | "Hole" | "Shell") => {
                design
                    .sizes
                    .insert(id, graph.sizes(id, node, &design.values));
            }
            _ => {}
        }
    }
    Ok(Some(design))
}

/// One integer token: `80 <u32le>`, a compact atom `81..D0`, or a paged atom
/// `D1..E4 <low>`.
fn int_token(bytes: &[u8], at: usize) -> Option<(u32, usize)> {
    match *bytes.get(at)? {
        0x80 => Some((View::u32_le_at(bytes, at + 1)?, at.checked_add(5)?)),
        byte @ 0x81..=0xd0 => Some((u32::from(byte - 0x81), at + 1)),
        byte @ 0xd1..=0xe4 => {
            let low = *bytes.get(at + 1)?;
            Some((u32::from(byte - 0xd1) * 256 + u32::from(low), at + 2))
        }
        _ => None,
    }
}

/// The owner token of a `7C09` head `<lead> 01 <type> [<word>] <owner> ...`.
fn head_owner(bytes: &[u8], object: &CatiaObjectRecord) -> Option<u32> {
    let start = usize::try_from(object.byte_offset).ok()?;
    let len = usize::try_from(object.byte_len).ok()?;
    let record = bytes.get(start..start.checked_add(len)?)?;
    let head_end = len.checked_sub(object.payload.size)?.checked_sub(6)?;
    let head = record.get(6..head_end)?;
    (record.get(head_end..head_end + 2) == Some(&[0x7c, 0x0a])).then_some(())?;
    let (&lead, rest) = head.split_first()?;
    if !matches!(lead, 0x14 | 0x1c | 0x54) || rest.first() != Some(&0x01) {
        return None;
    }
    let (_, mut at) = int_token(rest, 1)?;
    if lead == 0x1c {
        at = int_token(rest, at)?.1;
    }
    int_token(rest, at).map(|(owner, _)| owner)
}

/// One attribute entry of a `7C07` payload.
struct Attribute<'a> {
    name: &'a str,
    /// The bytes between the entry's type and its closing `FE`.
    values: &'a [u8],
}

/// Walk `<field> <token> <E8|E9> <type:2> [<flag>] <values> FE` entries to the
/// payload's final `FE`. An entry with no value closes with `FE FE`.
fn attributes<'a>(payload: &'a [u8], catalog: &'a CatiaCatalog) -> Option<Vec<Attribute<'a>>> {
    let mut entries = Vec::new();
    let mut at = 0;
    loop {
        if payload.get(at) == Some(&0xfe) {
            return (at + 1 == payload.len()).then_some(entries);
        }
        let (token, rest) = field_token(payload.get(at..)?)?;
        let name = token_entry(catalog, token)?.value.as_str();
        at = payload.len() - rest.len();
        at = int_token(payload, at)?.1;
        let opcode = *payload.get(at)?;
        let kind = *payload.get(at + 2)?;
        at += 3;
        match opcode {
            0xe8 => {}
            0xe9 => at += 1,
            _ => return None,
        }
        let start = at;
        if kind == 0x0a && payload.get(at) == Some(&0x37) {
            if let Some((count, after)) = int_token(payload, at + 1) {
                let end = after.checked_add(usize::try_from(count).ok()?)?;
                if count > 0 && payload.get(after) == Some(&0x81) && payload.get(end) == Some(&0xfe)
                {
                    at = end;
                }
            }
        }
        while *payload.get(at)? != 0xfe {
            at += match payload[at] {
                0xe6 => 9,
                0x80 | 0x32 => 5,
                0xd1..=0xe4 => 2,
                _ => 1,
            };
        }
        let values = payload.get(start..at)?;
        at += 1;
        if matches!(values, [] | [0x37]) && at + 1 < payload.len() && payload[at] == 0xfe {
            at += 1;
        }
        entries.push(Attribute { name, values });
    }
}

/// The scalars of a counted list `37 <count> 81 <scalar>{count}`, where a
/// scalar is `E6 <f64le>`, `E7` (one), `E8` (zero), or `E9` (minus one).
fn scalar_list(values: &[u8]) -> Option<Vec<f64>> {
    let [0x37, rest @ ..] = values else {
        return None;
    };
    let (count, at) = int_token(rest, 0)?;
    (rest.get(at) == Some(&0x81)).then_some(())?;
    let mut at = at + 1;
    let mut scalars = Vec::new();
    while at < rest.len() {
        let (value, len) = match rest[at] {
            0xe6 => (View::f64_le_at(rest, at + 1)?, 9),
            0xe7 => (1.0, 1),
            0xe8 => (0.0, 1),
            0xe9 => (-1.0, 1),
            _ => return None,
        };
        value.is_finite().then_some(())?;
        scalars.push(value);
        at += len;
    }
    (usize::try_from(count).ok() == Some(scalars.len())).then_some(scalars)
}

/// One tagged segment of a `7C0A` payload: a single entity, or the entities
/// of a counted list.
enum Segment {
    Entity(u32),
    List(Vec<u32>),
    Other,
}

impl<'a> Graph<'a> {
    fn node(&self, entity: u32) -> Option<&Node<'a>> {
        self.nodes.get(&entity)
    }

    fn data_block(&self, node: &Node<'a>) -> Option<Vec<f64>> {
        let entries = attributes(node.entity.value_payload(), self.catalog)?;
        let mut blocks = entries.iter().filter(|entry| entry.name == "DataBloc");
        let (Some(block), None) = (blocks.next(), blocks.next()) else {
            return None;
        };
        scalar_list(block.values)
    }

    /// The segments of a record's `7C0A` payload by field name, where the
    /// whole payload is segmented.
    fn segments(&self, node: &Node<'a>) -> Option<HashMap<&'a str, Segment>> {
        let payload = node.payload;
        let mut segments = HashMap::new();
        let mut at = 0;
        loop {
            if payload.get(at..)?.iter().all(|&byte| byte == 0xfe) && at < payload.len() {
                return Some(segments);
            }
            let (token, rest) = field_token(payload.get(at..)?)?;
            let name = token_entry(self.catalog, token)?.value.as_str();
            at = payload.len() - rest.len();
            let value = if payload.get(at) == Some(&0xfd) {
                let (_, after) = int_token(payload, at + 1)?;
                let (_, rest) = field_token(payload.get(after..)?)?;
                at = payload.len() - rest.len();
                Segment::Other
            } else {
                let (value, after) = int_token(payload, at)?;
                let list = (payload.get(after) == Some(&0x81))
                    .then(|| self.list(payload, after + 1, value))
                    .flatten();
                match list {
                    Some((items, end)) => {
                        at = end;
                        Segment::List(items)
                    }
                    None => {
                        at = after;
                        Segment::Entity(value)
                    }
                }
            };
            if segments.insert(name, value).is_some() {
                return None;
            }
        }
    }

    /// A counted list of `<entity> <persistent-id>` pairs that ends where a
    /// field or the final `FE` run starts.
    fn list(&self, payload: &[u8], start: usize, count: u32) -> Option<(Vec<u32>, usize)> {
        let mut at = start;
        let mut items = Vec::new();
        for _ in 0..count {
            let (entity, next) = int_token(payload, at)?;
            at = int_token(payload, next)?.1;
            items.push(entity);
        }
        let rest = payload.get(at..)?;
        let ends = rest.iter().all(|&byte| byte == 0xfe)
            || field_token(rest)
                .is_some_and(|(token, _)| token_entry(self.catalog, token).is_some());
        ends.then_some((items, at))
    }

    fn entity_of(segments: &HashMap<&'a str, Segment>, field: &str) -> Option<u32> {
        match segments.get(field)? {
            Segment::Entity(entity) => Some(*entity),
            _ => None,
        }
    }

    /// The scalar value record of `node`: a lead-`2` record of class
    /// `LENGTH`, `ANGLE`, or `Real` whose suffix holds one scalar.
    fn value(&self, node: &Node<'a>) -> Option<Value> {
        let quantity = match node.class? {
            "LENGTH" => Quantity::Length,
            "ANGLE" => Quantity::Angle,
            "Real" => Quantity::Real,
            _ => return None,
        };
        (node.entity.lead == 2).then_some(())?;
        let bits = match &node.entity.suffix_value()?.payload {
            CatiaEntitySuffixPayload::Evaluation { evaluation, .. } => evaluation.bits()?,
            _ => return None,
        };
        let value = f64::from_bits(bits);
        value.is_finite().then_some(())?;
        let (_, second) = field_token(node.entity.definition_prefix().get(2..)?)?;
        let (role, _) = field_token(second)?;
        Some(Value {
            object_record: node.object.id.clone(),
            quantity,
            role: token_entry(self.catalog, role)?.value.clone(),
            scalar: value,
            owner: node.owner,
        })
    }

    fn sketch(
        &self,
        ctx: &DecodeContext<'_>,
        id: u32,
        node: &Node<'a>,
        owner: u32,
    ) -> Result<Sketch, CodecError> {
        let frame = self
            .segments(node)
            .and_then(|segments| Self::entity_of(&segments, "AbsoluteAxis"))
            .and_then(|support| self.node(support))
            .filter(|support| support.class == Some("SketchSupport"))
            .and_then(|support| self.data_block(support))
            .and_then(|block| frame(&block));
        let mut entities = Vec::new();
        let mut unread = 0;
        for (&entity, member) in &self.nodes {
            if member.owner != Some(id)
                || !matches!(
                    member.class,
                    Some(POINT_CLASS | LINE_CLASS | CIRCLE_CLASS | ELLIPSE_CLASS)
                )
            {
                continue;
            }
            ctx.charge_entities(1, "read a CATIA sketch geometry record")?;
            let Some(geometry) = self
                .data_block(member)
                .and_then(|block| geometry(member.class, &block))
            else {
                unread += 1;
                continue;
            };
            let segments = self.segments(member).unwrap_or_default();
            let point = |field: &str| {
                Self::entity_of(&segments, field).filter(|point| {
                    self.node(*point).is_some_and(|point| {
                        point.class == Some(POINT_CLASS) && point.owner == Some(id)
                    })
                })
            };
            // A clockwise arc is stated counterclockwise from its stored end.
            let clockwise = member.class == Some(CIRCLE_CLASS)
                && self
                    .data_block(member)
                    .is_some_and(|block| block.get(6) == Some(&-1.0));
            let (start, end) = if clockwise {
                ("EndPoint", "StartPoint")
            } else {
                ("StartPoint", "EndPoint")
            };
            let open = matches!(geometry, Geometry::Line { .. } | Geometry::Arc { .. });
            entities.push(Entity {
                id: entity,
                object_record: member.object.id.clone(),
                geometry,
                start: point(start).filter(|_| open),
                end: point(end).filter(|_| open),
                center: point("Center"),
            });
        }
        Ok(Sketch {
            object_record: node.object.id.clone(),
            owner,
            frame,
            entities,
            unread,
        })
    }

    fn extrude(&self, node: &Node<'a>) -> Extrude {
        let segments = self.segments(node).unwrap_or_default();
        let child = |field: &str, class: &str| {
            Self::entity_of(&segments, field)
                .and_then(|entity| self.node(entity))
                .filter(|child| child.class == Some(class))
        };
        let profile = child("Profile", "Profile")
            .and_then(|profile| self.segments(profile))
            .and_then(|segments| match segments.get("ProfileList") {
                Some(Segment::List(items)) => match items.as_slice() {
                    [sketch] => Some(*sketch),
                    _ => None,
                },
                _ => None,
            })
            .filter(|sketch| {
                self.node(*sketch)
                    .is_some_and(|sketch| sketch.class == Some(SKETCH_CLASS))
            });
        // The entity that supports the profile sketch's plane.
        let support = profile
            .and_then(|sketch| self.segments(self.node(sketch)?))
            .and_then(|sketch| Self::entity_of(&sketch, "AbsoluteAxis"))
            .and_then(|support| self.segments(self.node(support)?))
            .and_then(|support| Self::entity_of(&support, "GenerElts"));
        let named = child("Direction", "Axis1")
            .and_then(|axis| self.segments(axis))
            .and_then(|axis| Self::entity_of(&axis, "Direction"));
        let along_support = named.is_some() && named == support;
        let along_profile = named.is_some() && named == Self::entity_of(&segments, "Profile");
        let reversed = child("Direction", "Axis1")
            .filter(|_| along_profile || along_support)
            .and_then(|axis| attributes(axis.entity.value_payload(), self.catalog))
            .and_then(|entries| {
                let mut flags = entries.iter().filter(|entry| entry.name == "Rev");
                match (flags.next()?.values, flags.next()) {
                    ([0x37, 0x81], None) => Some(false),
                    ([0x37, 0x82], None) => Some(true),
                    _ => None,
                }
            });
        let limit = |field: &str| {
            let segments = self.segments(child(field, "Limit")?)?;
            let kind = Self::entity_of(&segments, "Type")
                .and_then(|kind| self.node(kind))
                .filter(|kind| kind.class == Some("PrismLimitType"))
                .and_then(|kind| match kind.entity.suffix_value()?.payload {
                    CatiaEntitySuffixPayload::Atom { value } => Some(value),
                    _ => None,
                })?;
            Some(Limit {
                kind,
                length: Self::entity_of(&segments, "Length"),
            })
        };
        Extrude {
            profile,
            reversed,
            along_support: reversed.is_some() && !along_profile,
            first: limit("EndLimit"),
            second: limit("StartLimit"),
        }
    }

    /// The size records `values` holds for the feature `id`, by the role
    /// each fills in the feature or in a record the feature owns.
    fn sizes(&self, id: u32, node: &Node<'a>, values: &BTreeMap<u32, Value>) -> Sizes {
        let mut sizes = Sizes::default();
        let owned = |owner: u32, role: &str| {
            let mut found = values
                .iter()
                .filter(|(_, value)| value.owner == Some(owner) && value.role == role)
                .map(|(entity, _)| *entity);
            match (found.next(), found.next()) {
                (Some(entity), None) => Some(entity),
                _ => None,
            }
        };
        let children = |class: &str| {
            self.nodes
                .iter()
                .filter(|(_, child)| child.owner == Some(id) && child.class == Some(class))
                .map(|(entity, _)| *entity)
                .collect::<Vec<_>>()
        };
        match node.class {
            Some("EdgeFillet") => {
                sizes.radii = children("CstEdgeRibbon")
                    .into_iter()
                    .filter_map(|ribbon| owned(ribbon, "Radius"))
                    .collect();
            }
            Some("Draft") => sizes.angle = owned(id, "Angle"),
            Some("Hole") => {
                sizes.diameter = owned(id, "Diameter");
                if let [limit] = children("HoleLimit").as_slice() {
                    sizes.depth = owned(*limit, "Depth");
                }
            }
            Some("Shell") => {
                sizes.inside = owned(id, "IntOffset");
                sizes.outside = owned(id, "ExtOffset");
            }
            _ => {}
        }
        sizes
    }
}

/// The frame of a support data block: the first axis, the second axis, and
/// the origin, three coordinates each.
fn frame(block: &[f64]) -> Option<SketchFrame> {
    let [hx, hy, hz, vx, vy, vz, ox, oy, oz] = *block else {
        return None;
    };
    let h = Vector3::new(hx, hy, hz);
    let v = Vector3::new(vx, vy, vz);
    Some(SketchFrame {
        origin: Point3::new(ox, oy, oz),
        normal: h.cross(v),
        u_axis: h,
    })
}

/// The geometry of a data block of the class's form.
fn geometry(class: Option<&str>, block: &[f64]) -> Option<Geometry> {
    use std::f64::consts::TAU;
    match (class?, block) {
        (POINT_CLASS, &[u, v]) => Some(Geometry::Point([u, v])),
        (LINE_CLASS, &[u, v, du, dv, from, to, _sense]) => Some(Geometry::Line {
            start: [u + from * du, v + from * dv],
            end: [u + to * du, v + to * dv],
        }),
        (CIRCLE_CLASS, &[u, v, turn, radius, from, to, sense]) => {
            if turn != 0.0 || radius <= 0.0 || sense.abs() != 1.0 {
                return None;
            }
            let (start, end) = if sense > 0.0 { (from, to) } else { (to, from) };
            let sweep = (end - start).rem_euclid(TAU);
            // A closed circle stores equal ends or ends a full turn apart.
            let closed = sweep < FULL_TURN_SLACK || TAU - sweep < FULL_TURN_SLACK;
            Some(if closed {
                Geometry::Circle {
                    center: [u, v],
                    radius,
                }
            } else {
                Geometry::Arc {
                    center: [u, v],
                    radius,
                    start: start.rem_euclid(TAU),
                    sweep,
                }
            })
        }
        (ELLIPSE_CLASS, &[u, v, turn, major, minor, from, to, _sense]) => {
            (turn == 0.0 && from == to && major >= minor && minor > 0.0).then_some(
                Geometry::Ellipse {
                    center: [u, v],
                    radii: [major, minor],
                },
            )
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests;
