use tabula_scene::{
    AppId, Content, Op, OpError, Patch, PatchError, Placement, Region, Revision, Scene, Surface,
    SurfaceId,
};

fn id(name: &str) -> SurfaceId {
    SurfaceId::new(name).unwrap()
}

fn whole(html: &str) -> Content {
    Content::Web {
        html: html.to_owned(),
        streaming: false,
    }
}

fn streaming(html: &str) -> Content {
    Content::Web {
        html: html.to_owned(),
        streaming: true,
    }
}

fn surface(name: &str, content: Content) -> Surface {
    Surface {
        id: id(name),
        title: name.to_uppercase(),
        content,
        placement: Placement::Fullscreen,
    }
}

/// A surface whose document is complete.
fn web(name: &str, html: &str) -> Surface {
    surface(name, whole(html))
}

/// A surface whose document is still being written.
fn stream(name: &str, html: &str) -> Surface {
    surface(name, streaming(html))
}

fn client(name: &str) -> Surface {
    surface(
        name,
        Content::Client {
            app_id: AppId::new(format!("org.example.{name}")).unwrap(),
        },
    )
}

fn append(name: &str, chunk: &str) -> Op {
    Op::AppendHtml {
        id: id(name),
        chunk: chunk.to_owned(),
    }
}

fn finish(name: &str) -> Op {
    Op::FinishHtml { id: id(name) }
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

fn content<'a>(scene: &'a Scene, name: &str) -> &'a Content {
    &scene.surface(&id(name)).unwrap().content
}

fn html<'a>(scene: &'a Scene, name: &str) -> &'a str {
    match content(scene, name) {
        Content::Web { html, .. } => html,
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
        app_id: AppId::new("org.example.Clock").unwrap(),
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
            content: whole(""),
        }],
        failed(0, OpError::UnknownSurface(id("photos"))),
    );
}

#[test]
fn append_html_continues_a_streaming_document() {
    let mut scene = scene_of(vec![stream("timer", "<h1>")]);
    apply(
        &mut scene,
        vec![append("timer", "05:00"), append("timer", "</h1>")],
    )
    .unwrap();

    assert_eq!(content(&scene, "timer"), &streaming("<h1>05:00</h1>"));
}

#[test]
fn finish_html_completes_a_streaming_document() {
    let mut scene = scene_of(vec![stream("timer", "")]);
    apply(&mut scene, vec![append("timer", "<h1>05:00</h1>")]).unwrap();
    apply(&mut scene, vec![finish("timer")]).unwrap();

    assert_eq!(content(&scene, "timer"), &whole("<h1>05:00</h1>"));
    assert_eq!(
        scene.surface(&id("timer")),
        Some(&web("timer", "<h1>05:00</h1>"))
    );
}

#[test]
fn a_document_can_be_opened_written_and_finished_in_one_patch() {
    let mut scene = Scene::default();
    apply(
        &mut scene,
        vec![
            open(stream("timer", "")),
            append("timer", "<h1>05:00</h1>"),
            finish("timer"),
        ],
    )
    .unwrap();

    assert_eq!(content(&scene, "timer"), &whole("<h1>05:00</h1>"));
}

#[test]
fn append_html_rejects_a_complete_document() {
    let mut scene = scene_of(vec![web("timer", "<h1>05:00</h1>")]);
    assert_rejected(
        &mut scene,
        vec![append("timer", "<p>")],
        failed(0, OpError::NotStreaming(id("timer"))),
    );
}

#[test]
fn append_html_rejects_a_document_that_was_finished() {
    let mut scene = scene_of(vec![stream("timer", "<h1>05:00</h1>")]);
    apply(&mut scene, vec![finish("timer")]).unwrap();
    assert_rejected(
        &mut scene,
        vec![append("timer", "<p>")],
        failed(0, OpError::NotStreaming(id("timer"))),
    );

    let mut scene = scene_of(vec![stream("timer", "<h1>05:00</h1>")]);
    assert_rejected(
        &mut scene,
        vec![finish("timer"), append("timer", "<p>")],
        failed(1, OpError::NotStreaming(id("timer"))),
    );
    assert_eq!(content(&scene, "timer"), &streaming("<h1>05:00</h1>"));
}

#[test]
fn finish_html_rejects_a_document_that_is_not_streaming() {
    let mut scene = scene_of(vec![web("timer", "<h1>05:00</h1>"), stream("notes", "")]);
    assert_rejected(
        &mut scene,
        vec![finish("timer")],
        failed(0, OpError::NotStreaming(id("timer"))),
    );
    assert_rejected(
        &mut scene,
        vec![finish("notes"), finish("notes")],
        failed(1, OpError::NotStreaming(id("notes"))),
    );
}

#[test]
fn append_html_and_finish_html_reject_a_client_surface() {
    let mut scene = scene_of(vec![client("terminal")]);
    assert_rejected(
        &mut scene,
        vec![append("terminal", "<p>")],
        failed(0, OpError::NotWeb(id("terminal"))),
    );
    assert_rejected(
        &mut scene,
        vec![finish("terminal")],
        failed(0, OpError::NotWeb(id("terminal"))),
    );
}

#[test]
fn append_html_and_finish_html_reject_an_unknown_id() {
    let mut scene = scene_of(vec![stream("timer", "")]);
    assert_rejected(
        &mut scene,
        vec![append("photos", "<p>")],
        failed(0, OpError::UnknownSurface(id("photos"))),
    );
    assert_rejected(
        &mut scene,
        vec![finish("photos")],
        failed(0, OpError::UnknownSurface(id("photos"))),
    );
}

#[test]
fn set_content_replaces_a_document_whether_complete_or_streaming() {
    let mut scene = scene_of(vec![web("timer", "<p>old</p>"), stream("notes", "<p>half")]);
    apply(
        &mut scene,
        vec![
            Op::SetContent {
                id: id("timer"),
                content: streaming("<h1>"),
            },
            append("timer", "05:00</h1>"),
            Op::SetContent {
                id: id("notes"),
                content: whole("<p>whole</p>"),
            },
        ],
    )
    .unwrap();

    assert_eq!(content(&scene, "timer"), &streaming("<h1>05:00</h1>"));
    assert_eq!(content(&scene, "notes"), &whole("<p>whole</p>"));
    assert_rejected(
        &mut scene,
        vec![append("notes", "<p>")],
        failed(0, OpError::NotStreaming(id("notes"))),
    );
}

#[test]
fn set_content_can_restart_a_stream_that_is_still_open() {
    let mut scene = scene_of(vec![stream("timer", "<p>abandoned")]);
    apply(
        &mut scene,
        vec![
            Op::SetContent {
                id: id("timer"),
                content: streaming(""),
            },
            append("timer", "<h1>05:00</h1>"),
            finish("timer"),
        ],
    )
    .unwrap();

    assert_eq!(content(&scene, "timer"), &whole("<h1>05:00</h1>"));
}

#[test]
fn a_surface_that_becomes_a_client_no_longer_takes_html() {
    let mut scene = scene_of(vec![stream("timer", "<h1>")]);
    apply(
        &mut scene,
        vec![Op::SetContent {
            id: id("timer"),
            content: client("timer").content,
        }],
    )
    .unwrap();

    assert_rejected(
        &mut scene,
        vec![finish("timer")],
        failed(0, OpError::NotWeb(id("timer"))),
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
            open(stream("timer", "<h1>")),
            append("timer", "05:00</h1>"),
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
    let mut scene = scene_of(vec![stream("photos", "<p>"), web("timer", "")]);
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
            append("photos", "more"),
            finish("photos"),
            Op::SetTitle {
                id: id("timer"),
                title: "Tea timer".to_owned(),
            },
            Op::Raise { id: id("photos") },
            Op::Close { id: id("photos") },
            Op::Close { id: id("missing") },
        ],
        failed(6, OpError::UnknownSurface(id("missing"))),
    );

    assert_eq!(scene.revision(), Revision(2));
    assert_eq!(stack(&scene), ["photos", "timer"]);
    assert_eq!(content(&scene, "photos"), &streaming("<p>"));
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
    let mut scene = scene_of(vec![stream("timer", "")]);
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
        ops: vec![append("timer", "<h1>05:00</h1>")],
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
        vec![Op::Raise { id: id("terminal") }, append("terminal", "<p>")],
    )
    .unwrap_err();

    assert_eq!(
        error.to_string(),
        "op at index 1 failed: surface `terminal` does not have web content"
    );

    let mut scene = scene_of(vec![web("timer", "<h1>05:00</h1>")]);
    for op in [append("timer", "<p>"), finish("timer")] {
        assert_eq!(
            apply(&mut scene, vec![op]).unwrap_err().to_string(),
            "op at index 0 failed: surface `timer` is not streaming: its document is complete \
             and can only be replaced, with set_content"
        );
    }
    assert_eq!(
        PatchError::Stale {
            expected: Revision(5),
            found: Revision(3),
        }
        .to_string(),
        "stale patch: base is revision 3 but the scene is at revision 5"
    );
}
