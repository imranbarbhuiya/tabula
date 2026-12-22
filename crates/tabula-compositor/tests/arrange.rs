use tabula_compositor::{
    arrange::{Arranger, Plan, Rect, Shown, Size, WindowInfo, placement_rect},
    control::WindowId,
};
use tabula_scene::{AppId, Layout, LayoutContent, LayoutSurface, Placement, Region, SurfaceId};

const OUTPUT: Size = Size { w: 1280, h: 800 };

fn id(name: &str) -> SurfaceId {
    SurfaceId::new(name).unwrap()
}

fn region(x: f64, y: f64, w: f64, h: f64) -> Placement {
    Placement::Region(Region::new(x, y, w, h).unwrap())
}

fn rect(x: i32, y: i32, w: i32, h: i32) -> Rect {
    Rect { x, y, w, h }
}

fn client(name: &str, app_id: &str, placement: Placement) -> LayoutSurface {
    LayoutSurface {
        id: id(name),
        content: LayoutContent::Client {
            app_id: AppId::new(app_id).unwrap(),
        },
        placement,
    }
}

fn web(name: &str) -> LayoutSurface {
    LayoutSurface {
        id: id(name),
        content: LayoutContent::Web,
        placement: Placement::Fullscreen,
    }
}

fn layout(surfaces: Vec<LayoutSurface>, focus: Option<&str>) -> Layout {
    Layout::new(surfaces, focus.map(id)).unwrap()
}

fn window(number: u64, app_id: &str) -> WindowInfo<'_> {
    WindowInfo {
        id: WindowId(number),
        app_id,
    }
}

fn plan(layout: &Layout, windows: &[WindowInfo<'_>]) -> Plan {
    Arranger::default().plan(layout, OUTPUT, windows)
}

/// Which window each surface shows, back to front.
fn pairs(plan: &Plan) -> Vec<(&str, u64)> {
    plan.shown()
        .iter()
        .map(|shown| (shown.surface.as_str(), shown.window.0))
        .collect()
}

fn left() -> Placement {
    region(0.0, 0.0, 0.5, 1.0)
}

fn right() -> Placement {
    region(0.5, 0.0, 0.5, 1.0)
}

#[test]
fn fullscreen_covers_the_output() {
    assert_eq!(
        placement_rect(Placement::Fullscreen, OUTPUT),
        Some(rect(0, 0, 1280, 800))
    );
}

#[test]
fn a_region_scales_to_the_output() {
    assert_eq!(placement_rect(left(), OUTPUT), Some(rect(0, 0, 640, 800)));
    assert_eq!(
        placement_rect(region(0.25, 0.5, 0.5, 0.25), OUTPUT),
        Some(rect(320, 400, 640, 200))
    );
    assert_eq!(
        placement_rect(region(0.25, 0.5, 0.5, 0.25), Size { w: 1920, h: 1080 }),
        Some(rect(480, 540, 960, 270))
    );
    assert_eq!(
        placement_rect(region(0.0, 0.0, 1.0, 1.0), OUTPUT),
        Some(rect(0, 0, 1280, 800))
    );
}

#[test]
fn regions_that_meet_share_a_pixel_boundary() {
    for width in [1280, 1281, 1366, 1000, 7] {
        let output = Size { w: width, h: 800 };
        let third = 1.0 / 3.0;
        let columns = [
            region(0.0, 0.0, third, 1.0),
            region(third, 0.0, third, 1.0),
            region(third + third, 0.0, third, 1.0),
        ]
        .map(|placement| placement_rect(placement, output).unwrap());

        assert_eq!(columns[0].x, 0, "width {width}");
        assert_eq!(columns[0].x + columns[0].w, columns[1].x, "width {width}");
        assert_eq!(columns[1].x + columns[1].w, columns[2].x, "width {width}");
        assert_eq!(columns[2].x + columns[2].w, width, "width {width}");
    }

    let wide = placement_rect(region(0.0, 0.0, 0.6, 1.0), OUTPUT).unwrap();
    let narrow = placement_rect(region(0.6, 0.0, 0.4, 1.0), OUTPUT).unwrap();
    assert_eq!(
        (wide, narrow),
        (rect(0, 0, 768, 800), rect(768, 0, 512, 800))
    );
}

#[test]
fn a_region_that_overshoots_within_epsilon_ends_at_the_edge() {
    let within = Region::EPSILON / 2.0;

    assert_eq!(
        placement_rect(region(-within, -within, 0.5, 0.5), OUTPUT),
        Some(rect(0, 0, 640, 400))
    );
    assert_eq!(
        placement_rect(region(0.5, 0.5, 0.5 + within, 0.5 + within), OUTPUT),
        Some(rect(640, 400, 640, 400))
    );
    assert_eq!(
        placement_rect(region(0.0, 0.0, 1.0 + within, 1.0 + within), OUTPUT),
        Some(rect(0, 0, 1280, 800))
    );

    // Large enough that the overshoot alone is more than half a pixel.
    let huge = Size {
        w: 4_000_000,
        h: 4_000_000,
    };
    assert_eq!(
        placement_rect(region(-within, 0.0, 1.0 + 2.0 * within, 1.0 + within), huge),
        Some(rect(0, 0, 4_000_000, 4_000_000))
    );
}

#[test]
fn a_region_is_never_empty_and_never_leaves_the_output() {
    assert_eq!(
        placement_rect(region(0.5, 0.5, 0.0001, 0.0001), OUTPUT),
        Some(rect(640, 400, 1, 1))
    );
    assert_eq!(
        placement_rect(region(0.99999, 0.99999, 0.00001, 0.00001), OUTPUT),
        Some(rect(1279, 799, 1, 1))
    );
    assert_eq!(
        placement_rect(left(), Size { w: 1, h: 1 }),
        Some(rect(0, 0, 1, 1))
    );
}

#[test]
fn an_output_without_pixels_holds_nothing() {
    for output in [
        Size { w: 0, h: 0 },
        Size { w: 1280, h: 0 },
        Size { w: -1, h: 800 },
    ] {
        assert!(output.is_empty());
        assert_eq!(placement_rect(Placement::Fullscreen, output), None);
        assert_eq!(placement_rect(left(), output), None);

        let layout = layout(vec![client("terminal", "foot", left())], Some("terminal"));
        let plan = Arranger::default().plan(&layout, output, &[window(1, "foot")]);
        assert_eq!(plan, Plan::default());
    }
}

#[test]
fn a_window_is_shown_where_the_surface_naming_its_app_id_is_placed() {
    let layout = layout(
        vec![
            client("terminal", "foot", left()),
            client("editor", "org.example.Editor", Placement::Fullscreen),
        ],
        Some("terminal"),
    );
    let plan = plan(
        &layout,
        &[window(1, "org.example.Editor"), window(2, "foot")],
    );

    assert_eq!(
        plan.shown(),
        [
            Shown {
                window: WindowId(2),
                surface: id("terminal"),
                rect: rect(0, 0, 640, 800),
                fullscreen: false,
                focused: true,
            },
            Shown {
                window: WindowId(1),
                surface: id("editor"),
                rect: rect(0, 0, 1280, 800),
                fullscreen: true,
                focused: false,
            },
        ]
    );
    assert_eq!(plan.get(WindowId(1)).unwrap().surface, id("editor"));
    assert_eq!(plan.focused(), Some(WindowId(2)));
}

#[test]
fn a_region_covering_the_output_is_not_fullscreen() {
    let layout = layout(
        vec![client("terminal", "foot", region(0.0, 0.0, 1.0, 1.0))],
        None,
    );
    let plan = plan(&layout, &[window(1, "foot")]);

    assert_eq!(plan.shown()[0].rect, rect(0, 0, 1280, 800));
    assert!(!plan.shown()[0].fullscreen);
}

#[test]
fn a_window_no_surface_names_is_hidden() {
    let layout = layout(vec![web("timer"), client("terminal", "foot", left())], None);
    let plan = plan(
        &layout,
        &[window(1, "foot"), window(2, "org.example.Editor")],
    );

    assert_eq!(pairs(&plan), [("terminal", 1)]);
    assert_eq!(plan.get(WindowId(2)), None);

    let nothing = Arranger::default().plan(&Layout::default(), OUTPUT, &[window(1, "foot")]);
    assert_eq!(nothing, Plan::default());
}

#[test]
fn windows_stack_in_the_order_of_their_surfaces() {
    let windows = [window(1, "a"), window(2, "b"), window(3, "c")];
    let surfaces = |order: [&str; 3]| {
        layout(
            order
                .into_iter()
                .map(|name| client(name, name, Placement::Fullscreen))
                .chain([web("timer")])
                .collect(),
            None,
        )
    };

    assert_eq!(
        pairs(&plan(&surfaces(["a", "b", "c"]), &windows)),
        [("a", 1), ("b", 2), ("c", 3)]
    );
    assert_eq!(
        pairs(&plan(&surfaces(["c", "a", "b"]), &windows)),
        [("c", 3), ("a", 1), ("b", 2)]
    );
}

#[test]
fn focus_follows_the_layout_only_onto_a_client_window() {
    let surfaces = || {
        vec![
            web("timer"),
            client("terminal", "foot", left()),
            client("editor", "org.example.Editor", right()),
        ]
    };
    let windows = [window(1, "foot"), window(2, "org.example.Editor")];
    let focused = |focus: Option<&str>, windows: &[WindowInfo<'_>]| {
        plan(&layout(surfaces(), focus), windows).focused()
    };

    assert_eq!(focused(Some("terminal"), &windows), Some(WindowId(1)));
    assert_eq!(focused(Some("editor"), &windows), Some(WindowId(2)));
    assert_eq!(focused(Some("timer"), &windows), None);
    assert_eq!(focused(None, &windows), None);
    // The focused surface's program has not opened a window yet.
    assert_eq!(focused(Some("editor"), &windows[..1]), None);
}

#[test]
fn the_same_inputs_give_the_same_plan_whatever_came_before() {
    let split = layout(
        vec![
            client("terminal", "foot", left()),
            client("editor", "org.example.Editor", right()),
        ],
        Some("editor"),
    );
    let other = layout(
        vec![client(
            "editor",
            "org.example.Editor",
            Placement::Fullscreen,
        )],
        None,
    );
    let foot = window(1, "foot");
    let editor = window(2, "org.example.Editor");
    let expected = plan(&split, &[foot, editor]);
    assert_eq!(pairs(&expected), [("terminal", 1), ("editor", 2)]);

    // The windows arrive one at a time, in either order, after the layout.
    let mut late = Arranger::default();
    assert_eq!(pairs(&late.plan(&split, OUTPUT, &[])), []);
    assert_eq!(
        pairs(&late.plan(&split, OUTPUT, &[editor])),
        [("editor", 2)]
    );
    assert_eq!(late.plan(&split, OUTPUT, &[foot, editor]), expected);

    // The layout arrives after the windows, by way of another layout and another output size.
    let mut detour = Arranger::default();
    detour.plan(&Layout::default(), OUTPUT, &[editor, foot]);
    detour.plan(&other, Size { w: 640, h: 480 }, &[editor, foot]);
    detour.plan(&split, Size { w: 640, h: 480 }, &[editor, foot]);
    assert_eq!(detour.plan(&split, OUTPUT, &[editor, foot]), expected);

    // A window is dropped from the layout and named again.
    let mut dropped = Arranger::default();
    dropped.plan(&split, OUTPUT, &[foot, editor]);
    assert_eq!(
        pairs(&dropped.plan(&other, OUTPUT, &[foot, editor])),
        [("editor", 2)]
    );
    assert_eq!(dropped.plan(&split, OUTPUT, &[foot, editor]), expected);
}

#[test]
fn of_windows_sharing_an_app_id_the_oldest_is_shown_and_the_next_takes_over() {
    let layout = layout(vec![client("terminal", "foot", left())], Some("terminal"));
    let mut arranger = Arranger::default();

    let both = [window(7, "foot"), window(3, "foot")];
    assert_eq!(
        pairs(&arranger.plan(&layout, OUTPUT, &both)),
        [("terminal", 3)]
    );

    let newer_only = [window(7, "foot")];
    let plan = arranger.plan(&layout, OUTPUT, &newer_only);
    assert_eq!(pairs(&plan), [("terminal", 7)]);
    assert_eq!(plan.focused(), Some(WindowId(7)));
}

#[test]
fn a_shown_window_keeps_its_surface_when_an_older_one_becomes_available() {
    let foot = layout(vec![client("terminal", "foot", left())], None);
    let mut arranger = Arranger::default();

    // Window 1 exists but goes by another app id while window 2 takes the surface.
    let before = [window(1, "launcher"), window(2, "foot")];
    assert_eq!(
        pairs(&arranger.plan(&foot, OUTPUT, &before)),
        [("terminal", 2)]
    );

    let after = [window(1, "foot"), window(2, "foot")];
    assert_eq!(
        pairs(&arranger.plan(&foot, OUTPUT, &after)),
        [("terminal", 2)]
    );
}

#[test]
fn surfaces_naming_the_same_app_id_show_one_window_each_and_keep_it() {
    let surfaces = |order: [&str; 2]| {
        layout(
            order
                .into_iter()
                .map(|name| {
                    let placement = if name == "one" { left() } else { right() };
                    client(name, "foot", placement)
                })
                .collect(),
            None,
        )
    };
    let windows = [window(1, "foot"), window(2, "foot"), window(3, "foot")];
    let mut arranger = Arranger::default();

    let plan = arranger.plan(&surfaces(["one", "two"]), OUTPUT, &windows);
    assert_eq!(pairs(&plan), [("one", 1), ("two", 2)]);
    assert_eq!(plan.get(WindowId(3)), None);

    // Raising a surface restacks the windows without swapping them.
    let raised = arranger.plan(&surfaces(["two", "one"]), OUTPUT, &windows);
    assert_eq!(pairs(&raised), [("two", 2), ("one", 1)]);
    assert_eq!(raised.get(WindowId(1)).unwrap().rect, rect(0, 0, 640, 800));

    // Closing window 1 hands its surface to the one that was waiting.
    let remaining = [window(2, "foot"), window(3, "foot")];
    let plan = arranger.plan(&surfaces(["two", "one"]), OUTPUT, &remaining);
    assert_eq!(pairs(&plan), [("two", 2), ("one", 3)]);
}

#[test]
fn a_surface_that_changes_its_app_id_changes_its_window() {
    let windows = [window(1, "foot"), window(2, "org.example.Editor")];
    let mut arranger = Arranger::default();

    let foot = layout(vec![client("main", "foot", left())], None);
    assert_eq!(
        pairs(&arranger.plan(&foot, OUTPUT, &windows)),
        [("main", 1)]
    );

    let editor = layout(vec![client("main", "org.example.Editor", left())], None);
    assert_eq!(
        pairs(&arranger.plan(&editor, OUTPUT, &windows)),
        [("main", 2)]
    );

    let page = layout(vec![web("main")], None);
    assert_eq!(pairs(&arranger.plan(&page, OUTPUT, &windows)), []);
}

#[test]
fn a_window_that_changes_its_app_id_leaves_its_surface() {
    let layout = layout(vec![client("terminal", "foot", left())], None);
    let mut arranger = Arranger::default();

    assert_eq!(
        pairs(&arranger.plan(&layout, OUTPUT, &[window(1, "foot")])),
        [("terminal", 1)]
    );
    assert_eq!(
        pairs(&arranger.plan(&layout, OUTPUT, &[window(1, "org.example.Editor")])),
        []
    );
}
