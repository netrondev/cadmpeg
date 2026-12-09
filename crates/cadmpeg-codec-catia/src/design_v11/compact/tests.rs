// SPDX-License-Identifier: Apache-2.0
use std::collections::{BTreeMap, HashMap};

use cadmpeg_core::decode::DecodeContext;
use cadmpeg_ir::design::dimension::Dimension;
use cadmpeg_ir::design::feature::FeatureOperation;
use cadmpeg_ir::design::ids::FeatureId;
use cadmpeg_ir::design::ops::shared::{Limit, Span};
use cadmpeg_ir::design::ops::swept::ExtrudeDirection;
use cadmpeg_ir::design::options::NativeOptions;
use cadmpeg_ir::design::selection::{PickTarget, Picks};
use cadmpeg_ir::CadIr;

use super::Compact;
use crate::design_v11::operations::{self, Stated};
use crate::design_v11::selections::Place;
use crate::native::compact_design::{
    CompactDesign, Entity, Extrude, Geometry, Limit as SourceLimit, Quantity, Sketch, Value,
};
use crate::operation::{Effect, Operation};

const PAD: u32 = 10;
const SKETCH: u32 = 20;

fn length(role: &str, value: f64, owner: u32) -> Value {
    Value {
        object_record: format!("catia:outer:object-record#{owner:010}"),
        quantity: Quantity::Length,
        role: role.to_owned(),
        scalar: value,
        owner: Some(owner),
    }
}

/// A pad whose sketch holds one line, with a limit record for each side.
fn design(first_kind: u32, against: f64) -> CompactDesign {
    let limit = |kind, length| SourceLimit {
        kind,
        length: Some(length),
    };
    CompactDesign {
        graph_offset: 7,
        sketches: BTreeMap::from([(
            SKETCH,
            Sketch {
                object_record: "catia:outer:object-record#0000000020".to_owned(),
                owner: PAD,
                frame: None,
                entities: vec![Entity {
                    id: 21,
                    object_record: "catia:outer:object-record#0000000021".to_owned(),
                    geometry: Geometry::Line {
                        start: [0.0, 0.0],
                        end: [3.0, 4.0],
                    },
                    start: None,
                    end: None,
                    center: None,
                }],
                unread: 0,
            },
        )]),
        values: BTreeMap::from([
            (31, length("Length", 12.5, 30)),
            (41, length("Length", against, 40)),
        ]),
        extrudes: BTreeMap::from([(
            PAD,
            Extrude {
                profile: Some(SKETCH),
                reversed: Some(true),
                along_support: false,
                first: Some(limit(first_kind, 31)),
                second: Some(limit(1, 41)),
            },
        )]),
        sizes: BTreeMap::new(),
        owners: HashMap::from([(SKETCH, PAD), (30, PAD), (40, PAD), (31, 30), (41, 40)]),
    }
}

fn pad(design: &CompactDesign) -> (Stated, CadIr, Vec<String>) {
    let arena = cadmpeg_core::decode::DecodeArena::new();
    let ctx = DecodeContext::new(
        &arena,
        &cadmpeg_core::decode::DecodePolicy::default(),
        cadmpeg_core::decode::DecodeDepth::Design,
    );
    let id = FeatureId::mint("catia:outer:feature#0000000007-0000000010").expect("feature id");
    let mut stated = operations::design(
        &Operation::Extrude {
            effect: Effect::Add,
        },
        Place::Unordered,
        NativeOptions::new(),
    )
    .expect("extrude");
    let mut compact = Compact::new(design);
    compact
        .feature(&ctx, PAD, &id, "Pad", Place::Unordered, &mut stated)
        .expect("fill the pad");
    let mut ir = CadIr::empty();
    let mut losses = Vec::new();
    let scope = cadmpeg_ir::ids::ProductDefinitionId::mint("catia:model:product-definition#root")
        .expect("scope id");
    compact
        .finish(&ctx, &mut ir, &scope, &mut losses)
        .expect("finish");
    let codes = losses
        .iter()
        .map(|loss| format!("{:?}", loss.code))
        .collect();
    (stated, ir, codes)
}

#[test]
fn a_pad_states_its_sketch_its_direction_and_its_length_limits() {
    let (stated, ir, _) = pad(&design(1, 0.0));
    let FeatureOperation::Extrude(extrude) = &stated.operation else {
        panic!("not an extrude");
    };
    let Picks::Named(picks) = &extrude.profile.picks else {
        panic!("profile is not named");
    };
    let sketch = &ir.design.sketches[0];
    assert_eq!(
        sketch.owner.as_str(),
        "catia:outer:feature#0000000007-0000000010"
    );
    assert!(picks
        .as_slice()
        .iter()
        .all(|pick| pick.target == PickTarget::Sketch(sketch.id.clone())));
    assert_eq!(
        extrude.direction,
        Some(ExtrudeDirection::ProfileNormal {
            reversed: Some(Dimension::Literal(true)),
        })
    );
    let Some(Span::Between { start, end }) = &extrude.span else {
        panic!("no span");
    };
    assert_eq!(**start, Limit::AtOrigin);
    let Limit::Amount(Dimension::Parameter(depth)) = &**end else {
        panic!("end is not a bound amount");
    };
    let parameter = ir
        .design
        .parameters
        .iter()
        .find(|parameter| parameter.id == *depth)
        .expect("the bound parameter is stated");
    assert_eq!(
        parameter.value,
        Some(cadmpeg_ir::design::parameter::ParameterValue::Number(
            cadmpeg_ir::scalar::FiniteReal::new(12.5).expect("finite")
        ))
    );
    assert_eq!(stated.unstated, None);
    assert_eq!(ir.design.sketch_entities.len(), 1);
}

#[test]
fn a_length_against_the_direction_is_the_start_amount() {
    let (stated, _, _) = pad(&design(1, -4.0));
    let FeatureOperation::Extrude(extrude) = &stated.operation else {
        panic!("not an extrude");
    };
    let Some(Span::Between { start, .. }) = &extrude.span else {
        panic!("no span");
    };
    assert!(matches!(**start, Limit::Amount(Dimension::Parameter(_))));
}

#[test]
fn a_limit_of_another_type_leaves_the_span_unstated_and_is_reported() {
    let (stated, _, codes) = pad(&design(7, 0.0));
    let FeatureOperation::Extrude(extrude) = &stated.operation else {
        panic!("not an extrude");
    };
    assert_eq!(extrude.span, None);
    assert!(stated.unstated.is_some());
    assert!(codes
        .iter()
        .any(|code| code.contains("design.extrude-limit-unread")));
}
