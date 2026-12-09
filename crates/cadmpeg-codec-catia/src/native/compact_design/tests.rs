// SPDX-License-Identifier: Apache-2.0
use std::f64::consts::{FRAC_PI_2, PI, TAU};

use super::{frame, geometry, int_token, scalar_list, Geometry};

#[test]
fn integer_tokens_are_direct_compact_or_paged() {
    assert_eq!(int_token(&[0x80, 0x10, 0x27, 0, 0], 0), Some((10_000, 5)));
    assert_eq!(int_token(&[0x81], 0), Some((0, 1)));
    assert_eq!(int_token(&[0xd0], 0), Some((79, 1)));
    assert_eq!(int_token(&[0xd2, 0x05], 0), Some((261, 2)));
    assert_eq!(int_token(&[0xe5, 0x00], 0), None);
    assert_eq!(int_token(&[0xd2], 0), None);
}

#[test]
fn scalar_list_reads_doubles_and_the_three_short_scalars() {
    let mut bytes = vec![0x37, 0x85, 0x81, 0xe6];
    bytes.extend(2.5_f64.to_le_bytes());
    bytes.extend([0xe7, 0xe8, 0xe9]);
    assert_eq!(scalar_list(&bytes), Some(vec![2.5, 1.0, 0.0, -1.0]));
}

#[test]
fn scalar_list_refuses_a_count_that_differs_from_its_scalars() {
    assert_eq!(scalar_list(&[0x37, 0x84, 0x81, 0xe7, 0xe8]), None);
    assert_eq!(scalar_list(&[0x37, 0x83, 0x81, 0xe7, 0x42]), None);
}

#[test]
fn support_block_is_first_axis_second_axis_then_origin() {
    let frame = frame(&[-1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 5.0, 6.0, 7.0]).expect("frame");
    assert_eq!(
        (frame.origin.x, frame.origin.y, frame.origin.z),
        (5.0, 6.0, 7.0)
    );
    assert_eq!(
        (frame.u_axis.x, frame.u_axis.y, frame.u_axis.z),
        (-1.0, 0.0, 0.0)
    );
    assert_eq!(
        (frame.normal.x, frame.normal.y, frame.normal.z),
        (0.0, 1.0, 0.0)
    );
    assert!(super::frame(&[1.0, 0.0, 0.0]).is_none());
}

#[test]
fn line_block_is_a_point_a_direction_and_two_parameters() {
    assert_eq!(
        geometry(Some("2DLine"), &[1.0, 2.0, 0.0, 1.0, -3.0, 4.0, 1.0]),
        Some(Geometry::Line {
            start: [1.0, -1.0],
            end: [1.0, 6.0],
        })
    );
}

#[test]
fn circle_block_with_a_full_turn_is_a_circle() {
    assert_eq!(
        geometry(Some("2DCircle"), &[1.0, 2.0, 0.0, 3.0, 0.0, TAU, 1.0]),
        Some(Geometry::Circle {
            center: [1.0, 2.0],
            radius: 3.0,
        })
    );
}

#[test]
fn clockwise_arc_is_counterclockwise_from_its_stored_end() {
    assert_eq!(
        geometry(Some("2DCircle"), &[0.0, 0.0, 0.0, 3.0, PI, FRAC_PI_2, -1.0]),
        Some(Geometry::Arc {
            center: [0.0, 0.0],
            radius: 3.0,
            start: FRAC_PI_2,
            sweep: FRAC_PI_2,
        })
    );
    assert_eq!(
        geometry(Some("2DCircle"), &[0.0, 0.0, 0.0, 3.0, PI, FRAC_PI_2, 1.0]),
        Some(Geometry::Arc {
            center: [0.0, 0.0],
            radius: 3.0,
            start: PI,
            sweep: 3.0 * FRAC_PI_2,
        })
    );
}

#[test]
fn blocks_of_another_form_are_refused() {
    assert_eq!(
        geometry(Some("2DCircle"), &[0.0, 0.0, 0.5, 3.0, 0.0, 1.0, 1.0]),
        None
    );
    assert_eq!(
        geometry(Some("2DCircle"), &[0.0, 0.0, 0.0, -3.0, 0.0, 1.0, 1.0]),
        None
    );
    assert_eq!(geometry(Some("2DLine"), &[0.0, 0.0]), None);
    assert_eq!(
        geometry(Some("2DPoint"), &[4.0, 5.0]),
        Some(Geometry::Point([4.0, 5.0]))
    );
    assert_eq!(geometry(None, &[4.0, 5.0]), None);
}
