//! What a place on the stage stands for, with no page or server in sight.

use tabula_scene::{Region, SurfaceId};
use tabula_shell::{Element, ElementKind, Found, Point, SurfaceView, View};

fn id(name: &str) -> SurfaceId {
    SurfaceId::new(name).unwrap()
}

fn region(x: f64, y: f64, w: f64, h: f64) -> Region {
    Region::new(x, y, w, h).unwrap()
}

fn whole() -> Region {
    region(0.0, 0.0, 1.0, 1.0)
}

fn surface(name: &str, bounds: Region, elements: &[(u64, Region)]) -> SurfaceView {
    SurfaceView {
        id: id(name),
        bounds,
        elements: Some(
            elements
                .iter()
                .map(|(id, bounds)| Element {
                    alike: None,
                    id: *id,
                    kind: ElementKind::Card,
                    label: format!("element {id}"),
                    color: None,
                    bounds: *bounds,
                })
                .collect(),
        ),
    }
}

/// A stage as wide as it is tall, so that distances read the same both ways.
fn view(surfaces: Vec<SurfaceView>) -> View {
    View {
        aspect: 1.0,
        surfaces,
    }
}

fn point(x: f64, y: f64) -> Point {
    Point { x, y }
}

fn ids(found: &[Found]) -> Vec<u64> {
    found.iter().map(|found| found.element.id).collect()
}

#[test]
fn a_point_stands_for_the_smallest_element_there_and_then_for_those_around_it() {
    let view = view(vec![surface(
        "guide",
        whole(),
        &[
            (1, region(0.1, 0.1, 0.6, 0.6)),
            (2, region(0.2, 0.2, 0.3, 0.3)),
            (3, region(0.25, 0.25, 0.1, 0.1)),
            (4, region(0.8, 0.8, 0.1, 0.1)),
        ],
    )]);

    let found = view.at(point(0.3, 0.3));
    assert_eq!(ids(&found), [3, 2, 1]);
    assert!(
        found
            .iter()
            .all(|found| found.hit && found.surface == id("guide"))
    );
    assert_eq!(ids(&view.at(point(0.45, 0.45))), [2, 1]);
    assert_eq!(ids(&view.at(point(0.65, 0.65))), [1]);
}

#[test]
fn of_two_boxes_of_one_size_the_later_is_the_inner_one() {
    let same = region(0.2, 0.2, 0.2, 0.2);
    let view = view(vec![surface("guide", whole(), &[(1, same), (2, same)])]);

    assert_eq!(ids(&view.at(point(0.3, 0.3))), [2, 1]);
}

#[test]
fn an_edge_that_two_boxes_share_belongs_to_one_and_the_last_edge_of_the_stage_to_the_last() {
    let halves = view(vec![surface(
        "guide",
        whole(),
        &[
            (1, region(0.0, 0.0, 0.5, 1.0)),
            (2, region(0.5, 0.0, 0.5, 1.0)),
        ],
    )]);

    assert_eq!(ids(&halves.at(point(0.0, 0.0))), [1]);
    assert_eq!(ids(&halves.at(point(0.5, 0.5))), [2]);
    assert_eq!(ids(&halves.at(point(1.0, 1.0))), [2]);
}

#[test]
fn what_lies_under_another_surface_is_not_found_there() {
    let left = (1, region(0.1, 0.4, 0.2, 0.2));
    let right = (2, region(0.7, 0.4, 0.2, 0.2));
    let over_the_right = region(0.6, 0.0, 0.4, 1.0);
    let guide = surface("guide", whole(), &[left, right]);
    let point_right = point(0.8, 0.5);

    let covered = view(vec![
        guide.clone(),
        surface(
            "timer",
            over_the_right,
            &[(3, region(0.65, 0.45, 0.3, 0.1))],
        ),
    ]);
    assert_eq!(ids(&covered.at(point_right)), [3]);
    assert_eq!(
        covered.surface_at(point_right).map(|top| &top.id),
        Some(&id("timer"))
    );
    assert_eq!(covered.hidden_by(2), Some(&id("timer")));
    assert_eq!(covered.hidden_by(1), None);

    // The same with the order the other way round.
    let raised = view(vec![covered.surfaces[1].clone(), guide.clone()]);
    assert_eq!(ids(&raised.at(point_right)), [2]);
    assert_eq!(raised.hidden_by(3), Some(&id("guide")));

    // A surface of which nothing is known hides what is under it all the same, whether as
    // something hit or as something near.
    let unknown = view(vec![
        guide,
        SurfaceView {
            id: id("terminal"),
            bounds: over_the_right,
            elements: None,
        },
    ]);
    assert_eq!(ids(&unknown.at(point_right)), [0; 0]);
    assert_eq!(ids(&unknown.around(point_right, 0.1)), [0; 0]);
    assert_eq!(unknown.hidden_by(2), Some(&id("terminal")));
}

#[test]
fn an_element_that_shows_at_an_edge_of_another_surface_is_not_hidden() {
    let peeking = view(vec![
        surface("guide", whole(), &[(1, region(0.1, 0.1, 0.8, 0.8))]),
        surface("timer", region(0.3, 0.3, 0.6, 0.6), &[]),
    ]);

    assert_eq!(peeking.hidden_by(1), None);
    assert_eq!(peeking.hidden_by(99), None);
}

#[test]
fn an_element_is_hidden_by_how_much_of_it_is_covered_and_not_by_where() {
    let row = (1, region(0.0, 0.4, 1.0, 0.1));
    let under = |covers: &[(&str, Region)]| {
        let mut surfaces = vec![surface("guide", whole(), &[row])];
        surfaces.extend(
            covers
                .iter()
                .map(|(name, bounds)| surface(name, *bounds, &[])),
        );
        view(surfaces)
    };

    // The middle is covered, and more than a third shows beside it.
    let middle = region(0.18, 0.0, 0.64, 1.0);
    assert_eq!(under(&[("timer", middle)]).hidden_by(1), None);
    let nearly_all = region(0.05, 0.0, 0.9, 1.0);
    assert_eq!(
        under(&[("timer", nearly_all)]).hidden_by(1),
        Some(&id("timer"))
    );

    // Several hide it together, and the one that covers the most of it is the one to name.
    let left = region(0.0, 0.0, 0.3, 1.0);
    let rest = region(0.3, 0.3, 0.65, 0.3);
    assert_eq!(under(&[("left", left)]).hidden_by(1), None);
    assert_eq!(under(&[("rest", rest)]).hidden_by(1), None);
    let both = under(&[("rest", rest), ("left", left)]);
    assert_eq!(both.hidden_by(1), Some(&id("rest")));

    // What two cover counts once: a quarter shows, though the two come to more than the row.
    let twice = under(&[
        ("a", region(0.0, 0.0, 0.75, 1.0)),
        ("b", region(0.1, 0.4, 0.6, 0.05)),
        ("c", region(0.2, 0.42, 0.5, 0.2)),
    ]);
    assert_eq!(twice.hidden_by(1), None);

    // A surface beneath covers nothing.
    let mut beneath = under(&[("timer", whole())]);
    beneath.surfaces.reverse();
    assert_eq!(beneath.hidden_by(1), None);
}

#[test]
fn a_point_that_hits_nothing_stands_for_the_nearest_few() {
    let steps: Vec<(u64, Region)> = (0..8u32)
        .map(|n| {
            (
                u64::from(n) + 1,
                region(0.1, 0.1 + f64::from(n) * 0.02, 0.2, 0.01),
            )
        })
        .collect();
    let list = view(vec![surface("guide", whole(), &steps)]);

    let found = list.at(point(0.2, 0.09));
    assert_eq!(ids(&found), [1, 2, 3, 4, 5]);
    assert!(found.iter().all(|found| !found.hit));

    assert!(
        list.at(point(0.9, 0.9)).is_empty(),
        "nothing is anywhere near"
    );
}

#[test]
fn distance_is_what_it_is_on_the_screen_and_not_in_shares_of_it() {
    let beside = (1, region(0.0, 0.4, 0.4, 0.2));
    let below = (2, region(0.4, 0.6, 0.2, 0.2));
    let place = point(0.5, 0.49);
    let mut stage = view(vec![surface("guide", whole(), &[beside, below])]);

    assert_eq!(ids(&stage.at(place)), [1, 2]);
    stage.aspect = 16.0 / 9.0;
    assert_eq!(
        ids(&stage.at(place)),
        [2],
        "a tenth of the width of a wide screen is a long way"
    );
}

#[test]
fn a_rough_place_stands_for_what_most_of_it_lies_on_and_its_middle_counts_for_more() {
    let steps = [
        (1, region(0.1, 0.1, 0.5, 0.1)),
        (2, region(0.1, 0.2, 0.5, 0.1)),
        (3, region(0.1, 0.3, 0.5, 0.1)),
        (4, region(0.1, 0.4, 0.5, 0.1)),
    ];
    let list = view(vec![surface("guide", whole(), &steps)]);

    let found = list.around(point(0.3, 0.27), 0.15);
    assert_eq!(ids(&found), [2, 3, 1, 4]);
    assert!(found.iter().all(|found| found.hit));

    // Off the end of the list, the last one is still the likeliest.
    assert_eq!(ids(&list.around(point(0.3, 0.52), 0.08))[0], 4);
    // A place at the very corner of the stage has nothing beyond it to count.
    assert!(!list.around(point(0.0, 0.0), 0.2).is_empty());
}

#[test]
fn a_rough_place_inside_a_card_stands_for_the_card_when_little_of_it_lies_on_what_it_holds() {
    let card = (1, region(0.1, 0.1, 0.6, 0.6));
    let small = (2, region(0.3, 0.3, 0.04, 0.04));
    let large = (3, region(0.2, 0.2, 0.4, 0.4));

    let mostly_card = view(vec![surface("guide", whole(), &[card, small])]);
    assert_eq!(
        ids(&mostly_card.around(point(0.36, 0.36), 0.12)),
        [1, 2],
        "the small one is near the middle, and still the less likely"
    );
    assert_eq!(ids(&mostly_card.around(point(0.32, 0.32), 0.015)), [2, 1]);

    let mostly_inner = view(vec![surface("guide", whole(), &[card, large])]);
    assert_eq!(ids(&mostly_inner.around(point(0.4, 0.4), 0.1)), [3, 1]);
}

#[test]
fn a_rough_place_between_the_lines_on_a_card_stands_for_a_line_before_the_card() {
    let view = view(vec![surface(
        "guide",
        whole(),
        &[
            (1, region(0.1, 0.1, 0.6, 0.8)),
            (2, region(0.15, 0.3, 0.5, 0.06)),
            (3, region(0.15, 0.45, 0.5, 0.06)),
            (4, region(0.15, 0.6, 0.5, 0.06)),
        ],
    )]);

    assert_eq!(ids(&view.around(point(0.4, 0.47), 0.1)), [3, 1]);
    // An exact place is what it is.
    assert_eq!(ids(&view.at(point(0.4, 0.4))), [1]);
}

#[test]
fn a_rough_place_across_two_surfaces_finds_what_is_seen_of_both() {
    let across = view(vec![
        surface(
            "guide",
            region(0.0, 0.0, 0.5, 1.0),
            &[(1, region(0.3, 0.4, 0.2, 0.2))],
        ),
        surface(
            "timer",
            region(0.5, 0.0, 0.5, 1.0),
            &[(2, region(0.5, 0.4, 0.2, 0.2))],
        ),
    ]);

    let found = across.around(point(0.53, 0.5), 0.1);
    assert_eq!(ids(&found), [2, 1]);
    assert_eq!(found[0].surface, id("timer"));
    assert_eq!(found[1].surface, id("guide"));
}

#[test]
fn an_empty_stage_and_an_empty_surface_stand_for_nothing() {
    assert!(view(Vec::new()).at(point(0.5, 0.5)).is_empty());
    assert!(view(Vec::new()).surface_at(point(0.5, 0.5)).is_none());
    let empty = view(vec![surface("guide", whole(), &[])]);
    assert!(empty.at(point(0.5, 0.5)).is_empty());
    assert!(empty.around(point(0.5, 0.5), 0.5).is_empty());
    assert!(empty.element(1).is_none());
}
