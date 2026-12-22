//! The tools the front model changes the screen with: what it is told about them, and how the
//! arguments it sends are checked.
//!
//! A model's arguments are untrusted. Every refusal here is a sentence written for the model,
//! naming the argument and what is wrong with it, so that its next call can be right.

use serde::Deserialize;
use serde_json::{Value, json};
use tabula_live::{SessionConfig, ToolSpec};
use tabula_scene::{Op, Placement, SurfaceId};

use crate::prompts::FRONT_INSTRUCTIONS;

pub(crate) const OPEN_SURFACE: &str = "open_surface";
pub(crate) const REVISE_SURFACE: &str = "revise_surface";
pub(crate) const ARRANGE: &str = "arrange";
pub(crate) const LOOK: &str = "look";

const MAX_ID_CHARS: usize = 40;
const MAX_TITLE_CHARS: usize = 80;
const MAX_BRIEF_CHARS: usize = 8_000;
const MAX_STEPS: usize = 32;

/// The least share of the screen's width or height a surface may take. A document is read
/// from across a room, and nothing narrower can hold one.
const MIN_SIDE: f64 = 0.1;

/// The session a front model needs to run the screen: [`FRONT_INSTRUCTIONS`] and [`tools`].
pub fn session_config() -> SessionConfig {
    SessionConfig {
        instructions: FRONT_INSTRUCTIONS.to_owned(),
        tools: tools(),
        voice: None,
    }
}

/// The tools of the front model, as it is told about them.
pub fn tools() -> Vec<ToolSpec> {
    let id_of_existing = json!({
        "type": "string",
        "description": "The id of a surface that is on screen."
    });
    let placement = json!({
        "type": "object",
        "description": "Where the surface goes. {\"kind\": \"fullscreen\"} fills the screen. {\"kind\": \"region\", \"x\": 0.5, \"y\": 0, \"w\": 0.5, \"h\": 1} is a rectangle in fractions of the screen: x and y are its top-left corner measured from the screen's top-left corner, w and h its width and height. All four are between 0 and 1, x + w and y + h are at most 1, and w and h are at least 0.1. The example is the right half; the left half is x 0, y 0, w 0.5, h 1. Give x, y, w and h for a region and leave them out for fullscreen.",
        "properties": {
            "kind": { "type": "string", "enum": ["fullscreen", "region"] },
            "x": { "type": "number", "minimum": 0, "maximum": 1 },
            "y": { "type": "number", "minimum": 0, "maximum": 1 },
            "w": { "type": "number", "minimum": 0.1, "maximum": 1 },
            "h": { "type": "number", "minimum": 0.1, "maximum": 1 }
        },
        "required": ["kind"],
        "additionalProperties": false
    });
    let title = json!({
        "type": "string",
        "description": "A few words naming what the surface shows, such as \"Tea guide\"."
    });

    vec![
        ToolSpec {
            name: OPEN_SURFACE.to_owned(),
            description: "Put a new surface on the screen. A writer then writes its document from your brief, and the document appears on screen as it is written. This returns at once, before the document exists: say briefly what you are putting up and carry on. A notice tells you when the document is finished or has failed. Use this only for something that is not on screen yet. To change a surface that is already there, use revise_surface.".to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "id": {
                        "type": "string",
                        "description": "A short name you choose for the surface and refer to it by afterwards, such as \"tea-guide\" or \"timer\". Lowercase letters, digits and hyphens, at most 40 characters, and not the id of a surface already on screen."
                    },
                    "title": title,
                    "brief": {
                        "type": "string",
                        "description": "Everything the writer needs, because it knows nothing of the conversation: what the document is for, the actual content or facts to present, anything that should move or update by itself, and the mood if it matters. Be specific and complete. A few sentences to a few paragraphs."
                    },
                    "placement": placement
                },
                "required": ["id", "title", "brief", "placement"],
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: REVISE_SURFACE.to_owned(),
            description: "Have the document of a surface that is on screen written again, in the same place. With mode \"amend\" the writer starts from the document as it is and makes the change you describe, keeping the rest. With mode \"replace\" it writes a new document from your brief alone. This returns at once and is followed by a notice, like open_surface. The surface keeps showing its old document until the new one starts to arrive. If the surface is still being written, that writing is abandoned and starts over with your change taken into account.".to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "id": id_of_existing,
                    "mode": {
                        "type": "string",
                        "enum": ["amend", "replace"],
                        "description": "\"amend\" to change the current document, \"replace\" to write a different one."
                    },
                    "brief": {
                        "type": "string",
                        "description": "For \"amend\", the change to make, such as \"make the steps numbered and add a sixth: enjoy\". For \"replace\", everything the writer needs for the new document, as for open_surface."
                    }
                },
                "required": ["id", "mode", "brief"],
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: ARRANGE.to_owned(),
            description: "Move, resize, raise, focus, retitle or close surfaces. Takes a list of steps that are carried out in order as one change to the screen: if any step is wrong, none of them happens, and the error says which step and why. Surfaces may overlap, and one that was opened or raised later lies on top. Closing a surface that is still being written also stops the writing.".to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "ops": {
                        "type": "array",
                        "minItems": 1,
                        "description": "The steps, in the order to carry them out.",
                        "items": {
                            "anyOf": [
                                {
                                    "type": "object",
                                    "description": "Move or resize a surface.",
                                    "properties": {
                                        "op": { "type": "string", "enum": ["place"] },
                                        "id": id_of_existing,
                                        "placement": placement
                                    },
                                    "required": ["op", "id", "placement"],
                                    "additionalProperties": false
                                },
                                {
                                    "type": "object",
                                    "description": "Bring a surface to the top, over any it overlaps.",
                                    "properties": {
                                        "op": { "type": "string", "enum": ["raise"] },
                                        "id": id_of_existing
                                    },
                                    "required": ["op", "id"],
                                    "additionalProperties": false
                                },
                                {
                                    "type": "object",
                                    "description": "Give a surface the focus, or with id null take the focus from all of them.",
                                    "properties": {
                                        "op": { "type": "string", "enum": ["focus"] },
                                        "id": {
                                            "type": ["string", "null"],
                                            "description": "The id of a surface that is on screen, or null."
                                        }
                                    },
                                    "required": ["op", "id"],
                                    "additionalProperties": false
                                },
                                {
                                    "type": "object",
                                    "description": "Rename a surface. Its id stays the same.",
                                    "properties": {
                                        "op": { "type": "string", "enum": ["set_title"] },
                                        "id": id_of_existing,
                                        "title": title
                                    },
                                    "required": ["op", "id", "title"],
                                    "additionalProperties": false
                                },
                                {
                                    "type": "object",
                                    "description": "Take a surface off the screen.",
                                    "properties": {
                                        "op": { "type": "string", "enum": ["close"] },
                                        "id": id_of_existing
                                    },
                                    "required": ["op", "id"],
                                    "additionalProperties": false
                                }
                            ]
                        }
                    }
                },
                "required": ["ops"],
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: LOOK.to_owned(),
            description: "See what is on the screen now: every surface from back to front with its id, title, placement and whether its document is complete, still being written or failed, and which surface has the focus. Give an id to also get that surface's document as HTML, for when you need to know exactly what it says.".to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "id": {
                        "type": "string",
                        "description": "The id of a surface whose document you want to read. Leave it out for the overview alone."
                    }
                },
                "additionalProperties": false
            }),
        },
    ]
}

/// A call whose arguments have been checked.
#[derive(Debug, PartialEq)]
pub(crate) enum Command {
    Open {
        id: SurfaceId,
        title: String,
        brief: String,
        placement: Placement,
    },
    Revise {
        id: SurfaceId,
        mode: Mode,
        brief: String,
    },
    /// One scene op for each step of the call, in the same order.
    Arrange {
        ops: Vec<Op>,
    },
    Look {
        id: Option<SurfaceId>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Mode {
    Amend,
    Replace,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OpenArguments {
    id: String,
    title: String,
    brief: String,
    placement: Value,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReviseArguments {
    id: String,
    mode: Mode,
    brief: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ArrangeArguments {
    ops: Vec<Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LookArguments {
    id: Option<String>,
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Step {
    Place {
        id: String,
        placement: Value,
    },
    Raise {
        id: String,
    },
    Focus {
        // Without this the field could be left out, and a forgotten id would take the focus
        // from every surface.
        #[serde(deserialize_with = "Option::deserialize")]
        id: Option<String>,
    },
    SetTitle {
        id: String,
        title: String,
    },
    Close {
        id: String,
    },
}

/// Checks the arguments of a call to the tool called `name`.
pub(crate) fn parse(name: &str, arguments: Value) -> Result<Command, String> {
    match name {
        OPEN_SURFACE => {
            let arguments: OpenArguments = object(arguments)?;
            Ok(Command::Open {
                id: surface_id("id", arguments.id)?,
                title: title("title", arguments.title)?,
                brief: brief(arguments.brief)?,
                placement: placement("placement", arguments.placement)?,
            })
        }
        REVISE_SURFACE => {
            let arguments: ReviseArguments = object(arguments)?;
            Ok(Command::Revise {
                id: surface_id("id", arguments.id)?,
                mode: arguments.mode,
                brief: brief(arguments.brief)?,
            })
        }
        ARRANGE => {
            let ArrangeArguments { ops } = object(arguments)?;
            if ops.is_empty() {
                return Err("ops: give at least one step".to_owned());
            }
            if ops.len() > MAX_STEPS {
                return Err(format!(
                    "ops: {} steps are too many for one call, the most is {MAX_STEPS}",
                    ops.len()
                ));
            }
            let ops = ops
                .into_iter()
                .enumerate()
                .map(|(index, step)| op(step).map_err(|wrong| format!("ops[{index}]: {wrong}")))
                .collect::<Result<_, _>>()?;
            Ok(Command::Arrange { ops })
        }
        LOOK => {
            let arguments: LookArguments = object(arguments)?;
            Ok(Command::Look {
                id: arguments.id.map(|id| surface_id("id", id)).transpose()?,
            })
        }
        other => Err(format!(
            "there is no tool called `{other}`. The tools are {OPEN_SURFACE}, {REVISE_SURFACE}, \
             {ARRANGE} and {LOOK}."
        )),
    }
}

fn object<T: for<'de> Deserialize<'de>>(arguments: Value) -> Result<T, String> {
    if !arguments.is_object() {
        return Err("the arguments have to be a JSON object".to_owned());
    }
    serde_json::from_value(arguments).map_err(|error| format!("arguments: {error}"))
}

fn op(step: Value) -> Result<Op, String> {
    if !step.is_object() {
        return Err("a step has to be a JSON object with an `op`".to_owned());
    }
    let step: Step = serde_json::from_value(step).map_err(|error| error.to_string())?;
    Ok(match step {
        Step::Place {
            id,
            placement: place,
        } => Op::Place {
            id: surface_id("id", id)?,
            placement: placement("placement", place)?,
        },
        Step::Raise { id } => Op::Raise {
            id: surface_id("id", id)?,
        },
        Step::Focus { id } => Op::Focus {
            id: id.map(|id| surface_id("id", id)).transpose()?,
        },
        Step::SetTitle { id, title: name } => Op::SetTitle {
            id: surface_id("id", id)?,
            title: title("title", name)?,
        },
        Step::Close { id } => Op::Close {
            id: surface_id("id", id)?,
        },
    })
}

fn surface_id(field: &str, id: String) -> Result<SurfaceId, String> {
    let well_formed = !id.is_empty()
        && id.chars().count() <= MAX_ID_CHARS
        && id
            .chars()
            .all(|character| matches!(character, 'a'..='z' | '0'..='9' | '-'));
    if !well_formed {
        return Err(format!(
            "{field}: {id:?} is not a surface id. An id is 1 to {MAX_ID_CHARS} lowercase \
             letters, digits and hyphens, such as \"tea-guide\"."
        ));
    }
    SurfaceId::new(id).map_err(|error| format!("{field}: {error}"))
}

fn title(field: &str, title: String) -> Result<String, String> {
    let title = title.trim();
    if title.is_empty() {
        return Err(format!("{field}: must not be empty"));
    }
    let length = title.chars().count();
    if length > MAX_TITLE_CHARS {
        return Err(format!(
            "{field}: {length} characters is too long for a title, the most is {MAX_TITLE_CHARS}"
        ));
    }
    if title.chars().any(char::is_control) {
        return Err(format!("{field}: must be a single line of plain text"));
    }
    Ok(title.to_owned())
}

fn brief(brief: String) -> Result<String, String> {
    let brief = brief.trim();
    if brief.is_empty() {
        return Err("brief: must not be empty. Say what the document should show.".to_owned());
    }
    let length = brief.chars().count();
    if length > MAX_BRIEF_CHARS {
        return Err(format!(
            "brief: {length} characters is too long, the most is {MAX_BRIEF_CHARS}. Keep what \
             the document needs and leave out the rest."
        ));
    }
    Ok(brief.to_owned())
}

fn placement(field: &str, placement: Value) -> Result<Placement, String> {
    if !placement.is_object() {
        return Err(format!(
            "{field}: must be an object such as {{\"kind\": \"fullscreen\"}}"
        ));
    }
    let placement: Placement =
        serde_json::from_value(placement).map_err(|error| format!("{field}: {error}"))?;
    if let Placement::Region(region) = placement
        && (region.w() < MIN_SIDE || region.h() < MIN_SIDE)
    {
        return Err(format!(
            "{field}: w and h must each be at least {MIN_SIDE}, a tenth of the screen, or the \
             surface is too small to read"
        ));
    }
    Ok(placement)
}

#[cfg(test)]
mod tests {
    use tabula_scene::Region;

    use super::*;

    fn refusal(name: &str, arguments: Value) -> String {
        parse(name, arguments).expect_err("the call should be refused")
    }

    fn id(name: &str) -> SurfaceId {
        SurfaceId::new(name).unwrap()
    }

    #[test]
    fn a_well_formed_call_becomes_a_command() {
        assert_eq!(
            parse(
                OPEN_SURFACE,
                json!({
                    "id": "tea-guide",
                    "title": " Tea guide ",
                    "brief": "Five steps.\n",
                    "placement": { "kind": "region", "x": 0.5, "y": 0, "w": 0.5, "h": 1 }
                })
            ),
            Ok(Command::Open {
                id: id("tea-guide"),
                title: "Tea guide".to_owned(),
                brief: "Five steps.".to_owned(),
                placement: Placement::Region(Region::new(0.5, 0.0, 0.5, 1.0).unwrap()),
            })
        );
        assert_eq!(
            parse(
                REVISE_SURFACE,
                json!({ "id": "tea-guide", "mode": "amend", "brief": "Add a sixth step." })
            ),
            Ok(Command::Revise {
                id: id("tea-guide"),
                mode: Mode::Amend,
                brief: "Add a sixth step.".to_owned(),
            })
        );
        assert_eq!(parse(LOOK, json!({})), Ok(Command::Look { id: None }));
        assert_eq!(
            parse(LOOK, json!({ "id": "timer" })),
            Ok(Command::Look {
                id: Some(id("timer"))
            })
        );
    }

    #[test]
    fn every_step_of_an_arrangement_becomes_one_op_in_order() {
        let command = parse(
            ARRANGE,
            json!({ "ops": [
                { "op": "place", "id": "guide", "placement": { "kind": "fullscreen" } },
                { "op": "raise", "id": "guide" },
                { "op": "focus", "id": "guide" },
                { "op": "focus", "id": null },
                { "op": "set_title", "id": "guide", "title": "Tea" },
                { "op": "close", "id": "timer" }
            ] }),
        );

        assert_eq!(
            command,
            Ok(Command::Arrange {
                ops: vec![
                    Op::Place {
                        id: id("guide"),
                        placement: Placement::Fullscreen
                    },
                    Op::Raise { id: id("guide") },
                    Op::Focus {
                        id: Some(id("guide"))
                    },
                    Op::Focus { id: None },
                    Op::SetTitle {
                        id: id("guide"),
                        title: "Tea".to_owned()
                    },
                    Op::Close { id: id("timer") },
                ]
            })
        );
    }

    #[test]
    fn a_refusal_names_the_argument_and_what_is_wrong_with_it() {
        let open = |change: fn(&mut Value)| {
            let mut arguments = json!({
                "id": "guide",
                "title": "Guide",
                "brief": "Five steps.",
                "placement": { "kind": "fullscreen" }
            });
            change(&mut arguments);
            refusal(OPEN_SURFACE, arguments)
        };

        assert_eq!(
            open(|arguments| arguments["id"] = json!("Tea Guide")),
            "id: \"Tea Guide\" is not a surface id. An id is 1 to 40 lowercase letters, digits \
             and hyphens, such as \"tea-guide\"."
        );
        assert_eq!(
            open(|arguments| arguments["title"] = json!("  ")),
            "title: must not be empty"
        );
        assert_eq!(
            open(|arguments| arguments["brief"] = json!("")),
            "brief: must not be empty. Say what the document should show."
        );
        assert_eq!(
            open(|arguments| arguments["placement"] = json!("left")),
            "placement: must be an object such as {\"kind\": \"fullscreen\"}"
        );
        assert_eq!(
            open(|arguments| arguments["placement"] = json!({ "kind": "left" })),
            "placement: unknown variant `left`, expected `fullscreen` or `region`"
        );
        assert_eq!(
            open(|arguments| {
                arguments["placement"] =
                    json!({ "kind": "region", "x": 0.6, "y": 0, "w": 0.5, "h": 1 });
            }),
            "placement: region must lie within the screen: x, y, x + w and y + h must all be \
             between 0 and 1"
        );
        assert_eq!(
            open(|arguments| {
                arguments["placement"] =
                    json!({ "kind": "region", "x": 0, "y": 0, "w": 0.05, "h": 1 });
            }),
            "placement: w and h must each be at least 0.1, a tenth of the screen, or the surface \
             is too small to read"
        );
        assert_eq!(
            open(|arguments| arguments["html"] = json!("<h1>Tea</h1>")),
            "arguments: unknown field `html`, expected one of `id`, `title`, `brief`, `placement`"
        );
        assert_eq!(
            open(|arguments| {
                arguments.as_object_mut().unwrap().remove("brief");
            }),
            "arguments: missing field `brief`"
        );
        assert_eq!(
            refusal(OPEN_SURFACE, json!("guide")),
            "the arguments have to be a JSON object"
        );
        assert_eq!(
            refusal(
                REVISE_SURFACE,
                json!({ "id": "guide", "mode": "append", "brief": "More." })
            ),
            "arguments: unknown variant `append`, expected `amend` or `replace`"
        );
        assert_eq!(
            refusal("write_html", json!({})),
            "there is no tool called `write_html`. The tools are open_surface, revise_surface, \
             arrange and look."
        );
    }

    #[test]
    fn a_refused_arrangement_says_which_step_was_wrong() {
        let arrange = |ops: Value| refusal(ARRANGE, json!({ "ops": ops }));
        let raise = json!({ "op": "raise", "id": "guide" });

        assert_eq!(arrange(json!([])), "ops: give at least one step");
        assert_eq!(
            arrange(json!([raise, { "op": "move", "id": "guide" }])),
            "ops[1]: unknown variant `move`, expected one of `place`, `raise`, `focus`, \
             `set_title`, `close`"
        );
        assert_eq!(
            arrange(json!([raise, raise, { "op": "focus" }])),
            "ops[2]: missing field `id`"
        );
        assert_eq!(
            arrange(json!([{ "op": "close", "id": "" }])),
            "ops[0]: id: \"\" is not a surface id. An id is 1 to 40 lowercase letters, digits \
             and hyphens, such as \"tea-guide\"."
        );
        assert_eq!(
            arrange(json!([
                raise,
                { "op": "place", "id": "guide", "placement": { "kind": "fullscreen", "x": 0 } }
            ])),
            "ops[1]: placement: unknown field `x`, there are no fields"
        );
        assert_eq!(
            arrange(json!([{ "op": "open", "surface": {} }])),
            "ops[0]: unknown variant `open`, expected one of `place`, `raise`, `focus`, \
             `set_title`, `close`"
        );
        assert_eq!(
            arrange(json!(["close guide"])),
            "ops[0]: a step has to be a JSON object with an `op`"
        );
        assert_eq!(
            arrange(Value::Array(vec![raise; 33])),
            "ops: 33 steps are too many for one call, the most is 32"
        );
    }
}
