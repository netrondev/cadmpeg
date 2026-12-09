// SPDX-License-Identifier: Apache-2.0
//! Sketches, parameters, and feature operands from the compact-form design
//! records (`catia.md` §7.3.3).

use std::collections::BTreeMap;

use cadmpeg_core::decode::DecodeContext;
use cadmpeg_core::text::NonBlankString;
use cadmpeg_core::CodecError;
use cadmpeg_ir::design::dimension::Dimension;
use cadmpeg_ir::design::expr::{Expression, Neutral};
use cadmpeg_ir::design::feature::FeatureOperation;
use cadmpeg_ir::design::ids::{FeatureId, ParameterId, SketchEntityId, SketchId};
use cadmpeg_ir::design::ops::dressup::{DraftAngle, FilletSet, FilletSize, HoleShape};
use cadmpeg_ir::design::ops::shared::{Limit, Span};
use cadmpeg_ir::design::ops::sketch::{
    DefiningRole, EntityDefinition, EntityRole, Planar, PlanarCurve, Sketch, SketchEntity,
};
use cadmpeg_ir::design::ops::swept::{Extrude, ExtrudeDirection};
use cadmpeg_ir::design::options::{NativeOptions, Thickness};
use cadmpeg_ir::design::parameter::{
    DesignParameter, ParameterDefinition, ParameterOwner, ParameterValue,
};
use cadmpeg_ir::design::selection::{Anchor, PickTarget};
use cadmpeg_ir::design::units::{Quantity as IrQuantity, UnitSymbol, ValueKind};
use cadmpeg_ir::ids::ProductDefinitionId;
use cadmpeg_ir::math::Point2;
use cadmpeg_ir::native::native_record_id;
use cadmpeg_ir::report::loss::LossNote;
use cadmpeg_ir::scalar::{Angle, FiniteReal, Length, PositiveLength};
use cadmpeg_ir::units::{FinitePoint2, UnitVector2};
use cadmpeg_ir::CadIr;

use super::operations::Stated;
use super::selections::{self, Place};
use super::{classes, parameters, sketches};
use crate::ids::neutral_history_id;
use crate::loss::{identity_statement, CatiaLossCode};
use crate::native::compact_design::{
    self as source, CompactDesign, Geometry, Quantity, Sizes, Value,
};
use crate::sketch::record::SketchRecord;

/// The compact records stated so far and what their statements leave unread.
pub(super) struct Compact<'a> {
    design: &'a CompactDesign,
    /// The stated feature of each record, by entity.
    features: BTreeMap<u32, FeatureId>,
    /// The stated sketches, by entity.
    stated: BTreeMap<u32, SketchId>,
    sketches: Vec<Sketch>,
    entities: Vec<SketchEntity<Planar>>,
    /// Sketches that hold geometry records that are not stated.
    geometry: Vec<String>,
    /// Extrusions with a limit that is not stated.
    limits: Vec<String>,
    /// Extrusions whose axis names the support of the sketch's plane.
    directions: Vec<String>,
}

impl<'a> Compact<'a> {
    pub(super) const fn new(design: &'a CompactDesign) -> Self {
        Self {
            design,
            features: BTreeMap::new(),
            stated: BTreeMap::new(),
            sketches: Vec::new(),
            entities: Vec::new(),
            geometry: Vec::new(),
            limits: Vec::new(),
            directions: Vec::new(),
        }
    }

    /// Fill the statement of the feature `id` of the record `entity` with
    /// what its compact records hold, and state the sketches it owns.
    pub(super) fn feature(
        &mut self,
        ctx: &DecodeContext<'_>,
        entity: u32,
        id: &FeatureId,
        class: &str,
        place: Place<'_>,
        stated: &mut Stated,
    ) -> Result<(), CodecError> {
        self.features.insert(entity, id.clone());
        if class == classes::SKETCH && !self.stated.contains_key(&entity) {
            if let Some(sketch) = self.sketch(ctx, entity, id, place.anchor())? {
                stated.operation = FeatureOperation::Sketch(sketch);
                stated.unstated = None;
            }
        }
        let design = self.design;
        for (&sketch, record) in &design.sketches {
            if record.owner == entity && !self.stated.contains_key(&sketch) {
                self.sketch(ctx, sketch, id, place.anchor())?;
            }
        }
        match &mut stated.operation {
            FeatureOperation::Extrude(extrude) => {
                if self.extrude(ctx, entity, id, place, extrude)? {
                    stated.unstated = None;
                }
            }
            operation => {
                if let Some(sizes) = design.sizes.get(&entity) {
                    self.sizes(entity, sizes, operation)?;
                }
            }
        }
        Ok(())
    }

    /// State the sketch of the record `entity` under the feature `owner`.
    fn sketch(
        &mut self,
        ctx: &DecodeContext<'_>,
        entity: u32,
        owner: &FeatureId,
        at: Anchor,
    ) -> Result<Option<SketchId>, CodecError> {
        let Some(record) = self.design.sketches.get(&entity) else {
            return Ok(None);
        };
        ctx.charge_entities(1, "project a CATIA sketch")?;
        let id = SketchId::from(neutral_history_id(
            &crate::native::design_object_id(self.design.graph_offset, entity),
            &cadmpeg_ir::identity_component!("sketch"),
        )?);
        self.sketches.push(sketches::sketch(
            &SketchRecord {
                id: id.clone(),
                feature: owner.clone(),
                native_ref: record.object_record.clone(),
                frame: record.frame,
            },
            NativeOptions::new(),
            at,
        ));
        if record.unread != 0 {
            self.geometry.push(format!(
                "{} ({} record(s))",
                record.object_record, record.unread
            ));
        }
        let mut roles = BTreeMap::<u32, Vec<EntityRole<Planar>>>::new();
        for curve in &record.entities {
            for (point, role) in [
                (curve.start, DefiningRole::Start),
                (curve.end, DefiningRole::End),
                (curve.center, DefiningRole::Center),
            ] {
                if let Some(point) = point {
                    roles.entry(point).or_default().push(EntityRole {
                        of: self.entity_id(curve.id)?,
                        role,
                    });
                }
            }
        }
        let mut unstated = 0_u32;
        for member in &record.entities {
            ctx.charge_entities(1, "project a CATIA sketch entity")?;
            let Some(curve) = planar_curve(member.geometry) else {
                unstated += 1;
                continue;
            };
            self.entities.push(SketchEntity {
                id: self.entity_id(member.id)?,
                sketch: id.clone(),
                definition: EntityDefinition::Free(curve),
                roles: roles.remove(&member.id).unwrap_or_default(),
                construction: None,
                centerline: None,
                native: None,
                native_options: NativeOptions::new(),
                source_settings: NativeOptions::new(),
                native_ref: native_record_id(member.object_record.clone()),
            });
        }
        if unstated != 0 {
            self.geometry.push(format!(
                "{} ({unstated} record(s) with no admitted curve)",
                record.object_record
            ));
        }
        self.stated.insert(entity, id.clone());
        Ok(Some(id))
    }

    fn entity_id(&self, entity: u32) -> Result<SketchEntityId, CodecError> {
        SketchEntityId::mint(format!(
            "catia:outer:sketch-entity#{:010}-{entity:010}",
            self.design.graph_offset
        ))
        .map_err(CodecError::malformed)
    }

    fn parameter_id(&self, entity: u32) -> Result<ParameterId, CodecError> {
        ParameterId::mint(format!(
            "catia:outer:parameter#{:010}-{entity:010}",
            self.design.graph_offset
        ))
        .map_err(CodecError::malformed)
    }

    /// The stated feature that owns the record `entity` through its owners.
    fn owner(&self, entity: u32) -> Option<&FeatureId> {
        let mut at = entity;
        // Owner chains are a few records long; the bound stops a cycle.
        for _ in 0..8 {
            at = *self.design.owners.get(&at)?;
            if let Some(feature) = self.features.get(&at) {
                return Some(feature);
            }
        }
        None
    }

    /// The length value record `entity` as a dimension: a binding where the
    /// feature `id` owns the record, else its literal.
    fn length<T>(
        &self,
        entity: u32,
        id: &FeatureId,
        admit: impl Fn(f64) -> Option<T>,
    ) -> Result<Option<Dimension<T>>, CodecError> {
        let Some(value) = self
            .design
            .values
            .get(&entity)
            .filter(|value| value.quantity == Quantity::Length)
        else {
            return Ok(None);
        };
        if self.owner(entity) == Some(id) {
            return Ok(admit(value.scalar)
                .is_some()
                .then_some(Dimension::Parameter(self.parameter_id(entity)?)));
        }
        Ok(admit(value.scalar).map(Dimension::Literal))
    }

    /// Fill an extrusion's profile, direction, and span. Returns whether all
    /// three are stated.
    fn extrude(
        &mut self,
        ctx: &DecodeContext<'_>,
        entity: u32,
        id: &FeatureId,
        place: Place<'_>,
        extrude: &mut Extrude,
    ) -> Result<bool, CodecError> {
        let Some(record) = self.design.extrudes.get(&entity) else {
            return Ok(false);
        };
        let mut complete = true;
        let profile = match record.profile {
            Some(sketch) => match self.stated.get(&sketch) {
                Some(stated) => Some(stated.clone()),
                None => self.sketch(ctx, sketch, id, place.anchor())?,
            },
            None => None,
        };
        match profile {
            Some(sketch) => {
                extrude.profile = selections::named(
                    place.anchor(),
                    vec![selections::picked(PickTarget::Sketch(sketch))],
                )?;
            }
            None => complete = false,
        }
        match record.reversed {
            Some(reversed) => {
                if record.along_support {
                    self.directions.push(id.to_string());
                }
                extrude.direction = Some(ExtrudeDirection::ProfileNormal {
                    reversed: Some(Dimension::Literal(reversed)),
                });
            }
            None => complete = false,
        }
        let amount = |limit: Option<source::Limit>| {
            let limit = limit.filter(|limit| limit.kind == source::LENGTH_LIMIT)?;
            let length = limit.length?;
            let value = self.design.values.get(&length)?.scalar;
            Some((length, value))
        };
        match (amount(record.first), amount(record.second)) {
            (Some((first, _)), Some((second, against))) => {
                let end = self.length(first, id, Length::new)?;
                let start = if against == 0.0 {
                    Some(Limit::AtOrigin)
                } else {
                    self.length(second, id, Length::new)?.map(Limit::Amount)
                };
                match (start, end) {
                    (Some(start), Some(end)) => {
                        extrude.span = Some(Span::Between {
                            start: Box::new(start),
                            end: Box::new(Limit::Amount(end)),
                        });
                    }
                    _ => complete = false,
                }
            }
            _ => {
                complete = false;
                let kinds = [record.first, record.second]
                    .map(|limit| limit.map_or_else(|| "unread".to_owned(), |l| l.kind.to_string()));
                self.limits
                    .push(format!("{id} (limit types {}, {})", kinds[0], kinds[1]));
            }
        }
        Ok(complete)
    }

    /// Fill the sizes of a fillet, a draft, a hole, or a shell.
    fn sizes(
        &self,
        entity: u32,
        sizes: &Sizes,
        operation: &mut FeatureOperation,
    ) -> Result<(), CodecError> {
        let Some(id) = self.features.get(&entity) else {
            return Ok(());
        };
        match operation {
            FeatureOperation::Fillet(fillet) => {
                let [FilletSet::Edges {
                    edges,
                    section,
                    spine,
                    hold,
                }] = fillet.sets.as_slice()
                else {
                    return Ok(());
                };
                let mut sets = Vec::new();
                for radius in &sizes.radii {
                    let Some(radius) = self.length(*radius, id, PositiveLength::new)? else {
                        return Ok(());
                    };
                    let mut section = section.clone();
                    section.size = Some(FilletSize::Radius(radius));
                    sets.push(FilletSet::Edges {
                        edges: edges.clone(),
                        section,
                        spine: spine.clone(),
                        hold: hold.clone(),
                    });
                }
                if !sets.is_empty() {
                    fillet.sets = sets;
                }
            }
            FeatureOperation::Draft(draft) => {
                let angle = sizes.angle.filter(|angle| {
                    self.owner(*angle) == Some(id)
                        && self.design.values.get(angle).is_some_and(|value| {
                            value.quantity == Quantity::Angle && value.scalar.abs() < 90.0
                        })
                });
                if let (Some(angle), [set]) = (angle, draft.sets.as_mut_slice()) {
                    set.angle = Some(DraftAngle::One(Dimension::Parameter(
                        self.parameter_id(angle)?,
                    )));
                }
            }
            FeatureOperation::Hole(hole) => {
                if let (Some(diameter), HoleShape::Bore(bore)) = (sizes.diameter, &mut hole.shape) {
                    bore.diameter = self.length(diameter, id, PositiveLength::new)?;
                }
            }
            FeatureOperation::Shell(shell) => {
                if let (Some(inside), Some(outside)) = (sizes.inside, sizes.outside) {
                    let inside = self.length(inside, id, Length::new)?;
                    let outside = self.length(outside, id, Length::new)?;
                    if inside.is_some() && outside.is_some() {
                        shell.thickness = Some(Thickness::Offsets { outside, inside });
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// Push the sketches, their entities, and the parameters of the stated
    /// features, and add to `losses` what the statements leave unread.
    pub(super) fn finish(
        self,
        ctx: &DecodeContext<'_>,
        ir: &mut CadIr,
        scope: &ProductDefinitionId,
        losses: &mut Vec<LossNote>,
    ) -> Result<(), CodecError> {
        let mut unowned = 0_usize;
        let mut owned = Vec::new();
        let mut roles = BTreeMap::<(&FeatureId, &str), u32>::new();
        for (&entity, value) in &self.design.values {
            let Some(owner) = self.owner(entity) else {
                unowned += 1;
                continue;
            };
            *roles.entry((owner, value.role.as_str())).or_default() += 1;
            owned.push((entity, value, owner));
        }
        let mut ranks = BTreeMap::<(&FeatureId, &str), u32>::new();
        for (entity, value, owner) in owned {
            ctx.charge_entities(1, "project a CATIA value record")?;
            let key = (owner, value.role.as_str());
            let rank = ranks.entry(key).or_default();
            *rank += 1;
            // One feature owns several records of one role through its sketch and limits.
            let name = if roles[&key] == 1 {
                value.role.clone()
            } else {
                format!("{}.{rank}", value.role)
            };
            if let Some(parameter) = self.parameter(entity, value, name, owner, scope)? {
                ir.design.parameters.push(parameter);
            }
        }
        ir.design.parameters.sort_by(|a, b| a.id.cmp(&b.id));
        if !self.sketches.is_empty() {
            losses.push(CatiaLossCode::DesignSketchFlagsUnread.note(format!(
                "{} sketch(es) state no construction flag on their {} entities and none of \
                 their constraints, which the decoder does not read",
                self.sketches.len(),
                self.entities.len(),
            )));
        }
        for (records, code, statement) in [
            (
                self.geometry,
                CatiaLossCode::DesignSketchGeometryUnread,
                "sketch(es) hold geometry records that are not stated",
            ),
            (
                self.limits,
                CatiaLossCode::DesignExtrudeLimitUnread,
                "extrusion(s) state no span: a limit is unread or is of a type other than a length",
            ),
            (
                self.directions,
                CatiaLossCode::DesignExtrudeDirectionAssumed,
                "extrusion(s) whose axis names the support of the profile sketch's plane are stated along the sketch normal, which is assumed to be that support's normal",
            ),
        ] {
            if !records.is_empty() {
                losses.push(code.note(format!(
                    "{} {statement}: {}",
                    records.len(),
                    identity_statement(&records),
                )));
            }
        }
        if unowned != 0 {
            losses.push(CatiaLossCode::DesignValuesUnowned.note(format!(
                "{unowned} scalar value record(s) that no stated feature owns are not stated as parameters"
            )));
        }
        ir.design.sketches.extend(self.sketches);
        ir.design.sketches.sort_by(|a, b| a.id.cmp(&b.id));
        ir.design.sketch_entities.extend(self.entities);
        ir.design.sketch_entities.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(())
    }

    fn parameter(
        &self,
        entity: u32,
        value: &Value,
        name: String,
        owner: &FeatureId,
        scope: &ProductDefinitionId,
    ) -> Result<Option<DesignParameter>, CodecError> {
        let (quantity, unit, canonical) = match value.quantity {
            Quantity::Length => (IrQuantity::LENGTH, Some(UnitSymbol::Mm), value.scalar),
            Quantity::Angle => (
                IrQuantity::ANGLE,
                Some(UnitSymbol::Deg),
                value.scalar.to_radians(),
            ),
            Quantity::Real => (IrQuantity::REAL, None, value.scalar),
        };
        let (Some(literal), Some(canonical)) = (
            parameters::number(value.scalar, unit),
            FiniteReal::new(canonical),
        ) else {
            return Ok(None);
        };
        Ok(Some(DesignParameter {
            id: self.parameter_id(entity)?,
            scope: scope.clone(),
            owner: Some(ParameterOwner::Feature(owner.clone())),
            position: None,
            name: NonBlankString::new(name),
            kind: Some(ValueKind::Quantity(quantity)),
            unit: None,
            definition: ParameterDefinition::Expression(Expression::Neutral(Neutral(literal))),
            value: Some(ParameterValue::Number(canonical)),
            display: None,
            tolerance: None,
            decimals: None,
            comment: None,
            native_options: BTreeMap::default(),
            source_settings: BTreeMap::default(),
            native_ref: native_record_id(value.object_record.clone()),
        }))
    }
}

/// The design curve of stored geometry, where its numbers are admissible.
fn planar_curve(geometry: Geometry) -> Option<PlanarCurve> {
    let point = |[u, v]: [f64; 2]| FinitePoint2::new(Point2::new(u, v));
    Some(match geometry {
        Geometry::Point(at) => PlanarCurve::Point(point(at)?),
        Geometry::Line { start, end } => PlanarCurve::Line {
            start: point(start)?,
            end: point(end)?,
        },
        Geometry::Circle { center, radius } => PlanarCurve::Circle {
            center: point(center)?,
            radius: PositiveLength::new(radius)?,
        },
        Geometry::Arc {
            center,
            radius,
            start,
            sweep,
        } => PlanarCurve::Arc {
            center: point(center)?,
            radius: PositiveLength::new(radius)?,
            start: Angle::new(start)?,
            end: Angle::new(start + sweep)?,
        },
        Geometry::Ellipse { center, radii } => PlanarCurve::Ellipse {
            center: point(center)?,
            major: UnitVector2::new([1.0, 0.0])?,
            radii: [
                PositiveLength::new(radii[0])?,
                PositiveLength::new(radii[1])?,
            ],
            range: None,
        },
    })
}

#[cfg(test)]
mod tests;
