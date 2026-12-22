use tabula_scene::{
    Content, Op, OpError, Patch, PatchError, Placement, Region, Revision, Scene, Surface, SurfaceId,
};

fn id(name: &str) -> SurfaceId {
    SurfaceId::new(name).unwrap()
}

fn web(name: &str, html: &str) -> Surface {
    Surface {
        id: id(name),
        title: name.to_uppercase(),
        content: Content::Web {
            html: html.to_owned(),
        },
        placement: Placement::Fullscreen,
    }
}

fn client(name: &str) -> Surface {
    Surface {
        id: id(name),
        title: name.to_uppercase(),
        content: Content::Client {
            app_id: format!("org.example.{name}"),
        },
        placement: Placement::Fullscreen,
    }
}

fn open(surface: Surface) -> Op {
    Op::Open { surface }
}

fn apply(scene: &mut Scene, ops: Vec<Op>) -> Result<Revision, PatchError> {
    let base = scene.revision();
    scene.apply(&Patch { base, ops })
}

/// A scene at revision 1 holding the given surfaces, first at the back.
fn scene_of(surfaces: Vec<Surface>) -> Scene {
    let mut scene = Scene::default();
    apply(&mut scene, surfaces.into_iter().map(open).collect()).unwrap();
    scene
}

fn stack(scene: &Scene) -> Vec<&str> {
    scene
        .surfaces()
        .iter()
        .map(|surface| surface.id.as_str())
        .collect()
}

fn html<'a>(scene: &'a Scene, name: &str) -> &'a str {
    match &scene.surface(&id(name)).unwrap().content {
        Content::Web { html } => html,
        Content::Client { .. } => panic!("{name} is not a web surface"),
    }
}

/// Applies `ops`, expecting `expected`, and checks that the scene did not change at all.
fn assert_rejected(scene: &mut Scene, ops: Vec<Op>, expected: PatchError) {
    let before = scene.clone();
    assert_eq!(apply(scene, ops), Err(expected));
    assert_eq!(*scene, before);
}

fn failed(index: usize, error: OpError) -> PatchError {
    PatchError::Op { index, error }
}

#[test]
fn default_scene_is_empty_at_revision_zero() {
    let scene = Scene::default();
    assert_eq!(scene.revision(), Revision(0));
    assert!(scene.surfaces().is_empty());
    assert_eq!(scene.focus(), None);
}

#[test]
fn open_adds_the_surface_on_top_without_focusing_it() {
    let mut scene = scene_of(vec![web("photos", ""), web("timer", "")]);
    apply(&mut scene, vec![open(client("terminal"))]).unwrap();

    assert_eq!(stack(&scene), ["photos", "timer", "terminal"]);
    assert_eq!(scene.surface(&id("terminal")), Some(&client("terminal")));
    assert_eq!(scene.focus(), None);
}

#[test]
fn open_rejects_an_id_already_in_the_scene() {
    let mut scene = scene_of(vec![web("timer", "")]);
    assert_rejected(
        &mut scene,
        vec![open(client("timer"))],
        failed(0, OpError::DuplicateSurface(id("timer"))),
    );
}

#[test]
fn open_rejects_an_id_opened_earlier_in_the_same_patch() {
    let mut scene = Scene::default();
    assert_rejected(
        &mut scene,
        vec![open(web("timer", "")), open(web("timer", ""))],
        failed(1, OpError::DuplicateSurface(id("timer"))),
    );
}

#[test]
fn close_removes_the_surface_and_keeps_the_order_of_the_rest() {
    let mut scene = scene_of(vec![web("photos", ""), web("timer", ""), web("notes", "")]);
    apply(&mut scene, vec![Op::Close { id: id("timer") }]).unwrap();

    assert_eq!(stack(&scene), ["photos", "notes"]);
    assert_eq!(scene.surface(&id("timer")), None);
}

#[test]
fn close_rejects_an_unknown_id() {
    let mut scene = scene_of(vec![web("timer", "")]);
    assert_rejected(
        &mut scene,
        vec![Op::Close { id: id("photos") }],
        failed(0, OpError::UnknownSurface(id("photos"))),
    );
}

#[test]
fn closing_the_focused_surface_clears_focus() {
    let mut scene = scene_of(vec![web("photos", ""), web("timer", "")]);
    apply(
        &mut scene,
        vec![Op::Focus {
            id: Some(id("timer")),
        }],
    )
    .unwrap();

    apply(&mut scene, vec![Op::Close { id: id("timer") }]).unwrap();
    assert_eq!(scene.focus(), None);
}

#[test]
fn closing_another_surface_keeps_focus() {
    let mut scene = scene_of(vec![web("photos", ""), web("timer", "")]);
    apply(
        &mut scene,
        vec![Op::Focus {
            id: Some(id("timer")),
        }],
    )
    .unwrap();

    apply(&mut scene, vec![Op::Close { id: id("photos") }]).unwrap();
    assert_eq!(scene.focus(), Some(&id("timer")));
}

#[test]
fn set_content_replaces_the_content_whatever_its_kind() {
    let mut scene = scene_of(vec![web("timer", "<p>old</p>")]);
    let content = Content::Client {
        app_id: "org.example.Clock".to_owned(),
    };
    apply(
        &mut scene,
        vec![Op::SetContent {
            id: id("timer"),
            content: content.clone(),
        }],
    )
    .unwrap();

    assert_eq!(scene.surface(&id("timer")).unwrap().content, content);
}

#[test]
fn set_content_rejects_an_unknown_id() {
    let mut scene = scene_of(vec![web("timer", "")]);
    assert_rejected(
        &mut scene,
        vec![Op::SetContent {
            id: id("photos"),
            content: Content::Web {
                html: String::new(),
            },
        }],
        failed(0, OpError::UnknownSurface(id("photos"))),
    );
}

#[test]
fn append_html_appends_to_a_web_surface() {
    let mut scene = scene_of(vec![web("timer", "<h1>")]);
    apply(
        &mut scene,
        vec![
            Op::AppendHtml {
                id: id("timer"),
                chunk: "05:00".to_owned(),
            },
            Op::AppendHtml {
                id: id("timer"),
                chunk: "</h1>".to_owned(),
            },
        ],
    )
    .unwrap();

    assert_eq!(html(&scene, "timer"), "<h1>05:00</h1>");
}

#[test]
fn append_html_rejects_a_client_surface() {
    let mut scene = scene_of(vec![client("terminal")]);
    assert_rejected(
        &mut scene,
        vec![Op::AppendHtml {
            id: id("terminal"),
            chunk: "<p>".to_owned(),
        }],
        failed(0, OpError::NotWeb(id("terminal"))),
    );
}

#[test]
fn append_html_rejects_an_unknown_id() {
    let mut scene = scene_of(vec![web("timer", "")]);
    assert_rejected(
        &mut scene,
        vec![Op::AppendHtml {
            id: id("photos"),
            chunk: "<p>".to_owned(),
        }],
        failed(0, OpError::UnknownSurface(id("photos"))),
    );
}

#[test]
fn set_title_replaces_the_title() {
    let mut scene = scene_of(vec![web("timer", "")]);
    apply(
        &mut scene,
        vec![Op::SetTitle {
            id: id("timer"),
            title: "Tea timer".to_owned(),
        }],
    )
    .unwrap();

    assert_eq!(scene.surface(&id("timer")).unwrap().title, "Tea timer");
}

#[test]
fn set_title_rejects_an_unknown_id() {
    let mut scene = scene_of(vec![web("timer", "")]);
    assert_rejected(
        &mut scene,
        vec![Op::SetTitle {
            id: id("photos"),
            title: "Photos".to_owned(),
        }],
        failed(0, OpError::UnknownSurface(id("photos"))),
    );
}

#[test]
fn place_replaces_the_placement() {
    let mut scene = scene_of(vec![web("timer", "")]);
    let placement = Placement::Region(Region::new(0.5, 0.0, 0.5, 1.0).unwrap());
    apply(
        &mut scene,
        vec![Op::Place {
            id: id("timer"),
            placement,
        }],
    )
    .unwrap();

    assert_eq!(scene.surface(&id("timer")).unwrap().placement, placement);
}

#[test]
fn place_rejects_an_unknown_id() {
    let mut scene = scene_of(vec![web("timer", "")]);
    assert_rejected(
        &mut scene,
        vec![Op::Place {
            id: id("photos"),
            placement: Placement::Fullscreen,
        }],
        failed(0, OpError::UnknownSurface(id("photos"))),
    );
}

#[test]
fn raise_moves_the_surface_to_the_top_and_keeps_the_order_of_the_rest() {
    let mut scene = scene_of(vec![web("photos", ""), web("timer", ""), web("notes", "")]);

    apply(&mut scene, vec![Op::Raise { id: id("photos") }]).unwrap();
    assert_eq!(stack(&scene), ["timer", "notes", "photos"]);

    apply(&mut scene, vec![Op::Raise { id: id("notes") }]).unwrap();
    assert_eq!(stack(&scene), ["timer", "photos", "notes"]);
}

#[test]
fn raising_the_top_surface_changes_nothing_but_the_revision() {
    let mut scene = scene_of(vec![web("photos", ""), web("timer", "")]);
    assert_eq!(
        apply(&mut scene, vec![Op::Raise { id: id("timer") }]),
        Ok(Revision(2))
    );
    assert_eq!(stack(&scene), ["photos", "timer"]);
}

#[test]
fn raise_does_not_change_focus() {
    let mut scene = scene_of(vec![web("photos", ""), web("timer", "")]);
    apply(
        &mut scene,
        vec![
            Op::Focus {
                id: Some(id("timer")),
            },
            Op::Raise { id: id("photos") },
        ],
    )
    .unwrap();

    assert_eq!(scene.focus(), Some(&id("timer")));
}

#[test]
fn raise_rejects_an_unknown_id() {
    let mut scene = scene_of(vec![web("timer", "")]);
    assert_rejected(
        &mut scene,
        vec![Op::Raise { id: id("photos") }],
        failed(0, OpError::UnknownSurface(id("photos"))),
    );
}

#[test]
fn focus_sets_and_clears_focus_without_restacking() {
    let mut scene = scene_of(vec![web("photos", ""), web("timer", "")]);

    apply(
        &mut scene,
        vec![Op::Focus {
            id: Some(id("photos")),
        }],
    )
    .unwrap();
    assert_eq!(scene.focus(), Some(&id("photos")));
    assert_eq!(stack(&scene), ["photos", "timer"]);

    apply(&mut scene, vec![Op::Focus { id: None }]).unwrap();
    assert_eq!(scene.focus(), None);
}

#[test]
fn focus_rejects_an_unknown_id() {
    let mut scene = scene_of(vec![web("timer", "")]);
    assert_rejected(
        &mut scene,
        vec![Op::Focus {
            id: Some(id("photos")),
        }],
        failed(0, OpError::UnknownSurface(id("photos"))),
    );
}

#[test]
fn a_patch_advances_the_revision_by_one_however_many_ops_it_holds() {
    let mut scene = Scene::default();
    assert_eq!(
        apply(
            &mut scene,
            vec![open(web("photos", "")), open(web("timer", ""))]
        ),
        Ok(Revision(1))
    );
    assert_eq!(scene.revision(), Revision(1));

    assert_eq!(
        apply(&mut scene, vec![Op::Close { id: id("photos") }]),
        Ok(Revision(2))
    );
    assert_eq!(scene.revision(), Revision(2));
}

#[test]
fn later_ops_see_the_effect_of_earlier_ops() {
    let mut scene = Scene::default();
    apply(
        &mut scene,
        vec![
            open(web("timer", "<h1>")),
            Op::AppendHtml {
                id: id("timer"),
                chunk: "05:00</h1>".to_owned(),
            },
            Op::Focus {
                id: Some(id("timer")),
            },
        ],
    )
    .unwrap();

    assert_eq!(html(&scene, "timer"), "<h1>05:00</h1>");
    assert_eq!(scene.focus(), Some(&id("timer")));
}

#[test]
fn a_failing_op_leaves_the_earlier_ops_of_its_patch_unapplied() {
    let mut scene = scene_of(vec![web("photos", "<p>"), web("timer", "")]);
    apply(
        &mut scene,
        vec![Op::Focus {
            id: Some(id("photos")),
        }],
    )
    .unwrap();

    assert_rejected(
        &mut scene,
        vec![
            open(web("notes", "")),
            Op::AppendHtml {
                id: id("photos"),
                chunk: "more".to_owned(),
            },
            Op::SetTitle {
                id: id("timer"),
                title: "Tea timer".to_owned(),
            },
            Op::Raise { id: id("photos") },
            Op::Close { id: id("photos") },
            Op::Close { id: id("missing") },
        ],
        failed(5, OpError::UnknownSurface(id("missing"))),
    );

    assert_eq!(scene.revision(), Revision(2));
    assert_eq!(stack(&scene), ["photos", "timer"]);
    assert_eq!(html(&scene, "photos"), "<p>");
    assert_eq!(scene.focus(), Some(&id("photos")));
}

#[test]
fn a_stale_base_is_rejected_whether_behind_or_ahead() {
    let mut scene = scene_of(vec![web("timer", "")]);
    let before = scene.clone();

    for base in [Revision(0), Revision(2)] {
        let patch = Patch {
            base,
            ops: vec![Op::Close { id: id("timer") }],
        };
        assert_eq!(
            scene.apply(&patch),
            Err(PatchError::Stale {
                expected: Revision(1),
                found: base,
            })
        );
        assert_eq!(scene, before);
    }
}

#[test]
fn the_second_of_two_writers_on_the_same_base_is_told_it_lost() {
    let mut scene = scene_of(vec![web("timer", "")]);
    let base = scene.revision();
    let fast = Patch {
        base,
        ops: vec![Op::SetTitle {
            id: id("timer"),
            title: "Tea timer".to_owned(),
        }],
    };
    let slow = Patch {
        base,
        ops: vec![Op::AppendHtml {
            id: id("timer"),
            chunk: "<h1>05:00</h1>".to_owned(),
        }],
    };

    assert_eq!(scene.apply(&fast), Ok(Revision(2)));
    assert_eq!(
        scene.apply(&slow),
        Err(PatchError::Stale {
            expected: Revision(2),
            found: Revision(1),
        })
    );

    let rebased = Patch {
        base: scene.revision(),
        ..slow
    };
    assert_eq!(scene.apply(&rebased), Ok(Revision(3)));
    assert_eq!(html(&scene, "timer"), "<h1>05:00</h1>");
}

#[test]
fn an_empty_patch_is_rejected() {
    let mut scene = scene_of(vec![web("timer", "")]);
    assert_rejected(&mut scene, vec![], PatchError::Empty);
}

#[test]
fn a_scene_at_the_last_revision_rejects_further_patches() {
    let mut scene: Scene =
        serde_json::from_str(r#"{"revision":18446744073709551615,"surfaces":[],"focus":null}"#)
            .unwrap();
    assert_rejected(
        &mut scene,
        vec![open(web("timer", ""))],
        PatchError::RevisionExhausted,
    );
}

#[test]
fn errors_say_which_op_failed_and_why() {
    let mut scene = scene_of(vec![client("terminal")]);
    let error = apply(
        &mut scene,
        vec![
            Op::Raise { id: id("terminal") },
            Op::AppendHtml {
                id: id("terminal"),
                chunk: "<p>".to_owned(),
            },
        ],
    )
    .unwrap_err();

    assert_eq!(
        error.to_string(),
        "op at index 1 failed: surface `terminal` does not have web content"
    );
    assert_eq!(
        PatchError::Stale {
            expected: Revision(5),
            found: Revision(3),
        }
        .to_string(),
        "stale patch: base is revision 3 but the scene is at revision 5"
    );
}
