//! The tools the front model changes the screen with: what it is told about them, and how the
//! arguments it sends are checked.
//!
//! A model's arguments are untrusted. Every refusal here is a sentence written for the model,
//! naming the argument and what is wrong with it, so that its next call can be right.

use serde::Deserialize;
use serde_json::{Value, json};
use tabula_live::{SessionConfig, ToolSpec};
use tabula_scene::{Op, Placement, SurfaceId};
use tabula_shell::Point;

use crate::prompts::FRONT_INSTRUCTIONS;

pub(crate) const OPEN_SURFACE: &str = "open_surface";
pub(crate) const REVISE_SURFACE: &str = "revise_surface";
pub(crate) const ARRANGE: &str = "arrange";
pub(crate) const LOOK: &str = "look";
pub(crate) const HIGHLIGHT: &str = "highlight";

const MAX_ID_CHARS: usize = 40;
const MAX_TITLE_CHARS: usize = 80;
pub(crate) const MAX_BRIEF_CHARS: usize = 8_000;
const MAX_STEPS: usize = 32;

/// As many as a screen read from across a room can hold, and as many documents as are ever
/// written at once.
pub(crate) const MAX_SURFACES: usize = 8;

/// How far the width or the height of a surface has to be from the one its document is laid
/// out for before the document is written again to fit, as a percent of the larger of the two
/// lengths: a fifth. So a document stops suiting a surface that is four fifths as wide or as
/// tall as the one it is laid out for, or less, and one that is five fourths as wide or as
/// tall, or more. A surface made a fifth wider is not there yet.
///
/// The number is a judgement. A document sized in viewport units, as a writer is told to size
/// it, scales with its surface and has margins to give, so a nudge shows little, while half the
/// width leaves the text of a grid running over its cards. Writing again takes a writer up to
/// a minute and shows the document arriving a second time, which a nudge is not worth, and a
/// move changes neither length at all.
pub(crate) const MIN_REFIT_PERCENT: u32 = 20;

/// The most of a document that `look` gives the front model, in characters.
pub(crate) const MAX_LOOK_CHARS: usize = 24_000;

/// How far off a place may be that `look` is given without saying so, as a share of the screen:
/// about as well as someone's arm can be followed to a television from beside it.
const USUAL_SPREAD: f64 = 0.1;

/// The most that a place may be off. More would be half the screen, which is no place.
const MAX_SPREAD: f64 = 0.4;

/// The most of a refusal that is given back to the model, in characters. A refusal quotes
/// what the model sent, and what it sent can be any length.
const MAX_REFUSAL_CHARS: usize = 600;

/// The most of a name the model made up that a refusal quotes, in characters.
const MAX_QUOTED_CHARS: usize = 40;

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
        "description": "Where the surface goes. {\"kind\": \"fullscreen\"} fills the screen. {\"kind\": \"region\", \"x\": 0.5, \"y\": 0, \"w\": 0.5, \"h\": 1} is a rectangle in fractions of the screen: x and y are its top-left corner measured from the screen's top-left corner, w and h its width and height. All four are between 0 and 1, x + w and y + h are at most 1, and w and h are at least 0.1. The example is the right half; the left half is x 0, y 0, w 0.5, h 1. Give x, y, w and h for a region. For fullscreen give kind alone: a fullscreen placement with any of the four is refused.",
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
        "maxLength": MAX_TITLE_CHARS,
        "description": format!("A few words naming what the surface shows, such as \"Tea guide\". One line, at most {MAX_TITLE_CHARS} characters.")
    });

    vec![
        ToolSpec {
            name: OPEN_SURFACE.to_owned(),
            description: format!("Put a new surface on the screen. A writer then writes its document from your brief, and the document appears on screen as it is written. This returns at once, before the document exists: say briefly what you are putting up and carry on. A notice tells you when the document is finished or has failed. Use this only for something that is not on screen yet. To change a surface that is already there, use revise_surface. The screen holds at most {MAX_SURFACES} surfaces, so close one that is no longer needed before you open another."),
            parameters: json!({
                "type": "object",
                "properties": {
                    "id": {
                        "type": "string",
                        "maxLength": MAX_ID_CHARS,
                        "description": format!("A short name you choose for the surface and refer to it by afterwards, such as \"tea-guide\" or \"timer\". Lowercase letters, digits and hyphens, at most {MAX_ID_CHARS} characters, and not the id of a surface already on screen.")
                    },
                    "title": title,
                    "brief": {
                        "type": "string",
                        "maxLength": MAX_BRIEF_CHARS,
                        "description": format!("Everything the writer needs, because it knows nothing of the conversation: what the document is for, the actual content or facts to present, anything that should move or update by itself, and the mood if it matters. Be specific and complete. A few sentences to a few paragraphs, and at most {MAX_BRIEF_CHARS} characters.")
                    },
                    "placement": placement
                },
                "required": ["id", "title", "brief", "placement"],
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: REVISE_SURFACE.to_owned(),
            description: "Have the document of a surface that is on screen written again, in the same place. With mode \"amend\" the writer starts from the document as it is and makes the change you describe, keeping the rest. A document that does not suit the shape its surface has now is laid out to fit as well. With mode \"replace\" it writes a new document from your brief alone. This returns at once and is followed by a notice, like open_surface. The surface keeps showing its old document until the new one starts to arrive. If the surface is still being written, that writing is abandoned and starts over with your change taken into account. When the change is to one thing in the document, such as the step the person pointed at, give its number as element: the writer is then told exactly which one is meant, and your brief can call it \"this one\". The result repeats that element as it is now: when that is not the thing that was meant, put it right at once with another call. That call adds to the first and does not take it back, so let its brief also say to leave the first thing as it was, and name that thing by what it says or how it looks and where it is.".to_owned(),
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
                        "maxLength": MAX_BRIEF_CHARS,
                        "description": format!("For \"amend\", the change to make, such as \"make the steps numbered and add a sixth: enjoy\". For \"replace\", everything the writer needs for the new document, as for open_surface. At most {MAX_BRIEF_CHARS} characters.")
                    },
                    "element": {
                        "type": "integer",
                        "minimum": 1,
                        "description": "The number of the one element on this surface that the change is about, as look or the person's pointing gives it. Only for \"amend\". Leave it out when the change is to the document as a whole, and when the surface has no finished document yet, because it failed, is being written for the first time or is being replaced: then name the thing in the brief instead. When the change involves a second thing, as when two swap places, give the number of one and name the other in the brief by what it says or how it looks and where it is. The writer knows no numbers."
                    }
                },
                "required": ["id", "mode", "brief"],
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: ARRANGE.to_owned(),
            description: format!(
                "Move, resize, raise, retitle or close surfaces. Takes a list of steps that are carried out in order as one change to the screen: if any step is wrong, none of them happens, and the error says which step and why. Surfaces may overlap, and one that was opened or raised later lies on top. Closing a surface that is still being written also stops the writing. A document is laid out for the shape its surface had when it was written. When this call changes a surface's size and leaves it at {shrunk}% or less, or at {grown}% or more, of the width or height its document is laid out for, the document is written again to fit, with the same content. The comparison is with the shape the document is laid out for and not with the size before this call, so small changes add up over several calls. That happens by itself, and the result lists those surfaces as rewriting_to_fit. A complete document stays on screen until the new one starts to arrive, and a document that was still being written from a brief starts over from that brief for the new shape. The person did not ask for that rewrite, so do not announce it, and do not call revise_surface to make such a surface fit. No notice follows when a document has only been written again to fit: results show it as writing until that is done and as complete afterwards, and you should not wait for it. A notice does follow if the fitting fails, and a document you asked for and are still waiting on brings its notice as before. A document whose fitting ran into the length limit is not fitted again. When this call changes the size of such a surface and leaves it in a shape its document does not suit, the result lists it as too_long_to_fit: the document stays as it is and may not sit well there. You can give the surface a shape closer to the one its document is laid out for, which is the one it had before the fitting that failed, or have the document replaced with a shorter one, which you do with revise_surface in mode \"replace\" and a brief that asks for less.",
                shrunk = 100 - MIN_REFIT_PERCENT,
                grown = 10_000 / (100 - MIN_REFIT_PERCENT),
            ),
            parameters: json!({
                "type": "object",
                "properties": {
                    "ops": {
                        "type": "array",
                        "minItems": 1,
                        "maxItems": MAX_STEPS,
                        "description": format!("The steps, in the order to carry them out. At most {MAX_STEPS}."),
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
            description: format!("See what is on the screen now: every surface from back to front with its id, title, placement and whether its document is complete, still being written or failed. Give an id to also get that surface's document: its HTML, for when you need to know exactly what it says, and its elements, which are the things on it that a person could point at. Of a document longer than {MAX_LOOK_CHARS} characters you get the first {MAX_LOOK_CHARS}, marked as truncated. Give near instead to learn what is at a place on the screen, for when you can tell only roughly where the person is pointing: you get the few elements they most likely mean, the likeliest first. Position alone is a guess, so let what they said choose among them: \"the red one\" is the red one, even when it comes third. Each element is a line such as: 37: list item \"Warm the pot\", green, left, inside 35. That is its number, by which other tools take it, what it is, what it reads if it has words, its colour when that sets it apart, where on the screen it is and, when you gave an id, the element it lies in if there is one. When you gave near, a line ends in the surface the element is on instead, and in \"near that place\" when the element lies beside the place and not at it, and not_known_yet lists the surfaces there whose elements have not come in yet: look again in a moment. A number belongs to one element for good, and is no longer known once that element has gone from the screen."),
            parameters: json!({
                "type": "object",
                "properties": {
                    "id": {
                        "type": "string",
                        "description": "The id of a surface whose document you want to read. Leave it out for the overview alone."
                    },
                    "near": {
                        "type": "object",
                        "description": format!("A place on the screen. x and y are where it is, in fractions of the screen measured from its top-left corner, so x 0.5, y 0.5 is the middle. within is how far off that may be, as a fraction of the screen too: {USUAL_SPREAD} when you leave it out, more when you are less sure, and at most {MAX_SPREAD}. Give id or near, not both."),
                        "properties": {
                            "x": { "type": "number", "minimum": 0, "maximum": 1 },
                            "y": { "type": "number", "minimum": 0, "maximum": 1 },
                            "within": { "type": "number", "minimum": 0, "maximum": MAX_SPREAD }
                        },
                        "required": ["x", "y"],
                        "additionalProperties": false
                    }
                },
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: HIGHLIGHT.to_owned(),
            description: "Draw a frame around one element on the screen for a few seconds, so that the person sees which one you mean. Use it to ask \"this one?\" when you are not sure what they pointed at, or to show what you are talking about. It fades by itself and changes nothing. To mark several elements, call it once for each.".to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "element": {
                        "type": "integer",
                        "minimum": 1,
                        "description": "The number of the element, as look or the person's pointing gives it."
                    }
                },
                "required": ["element"],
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
        /// The element the change is about, when it is about one.
        element: Option<u64>,
    },
    /// One scene op for each step of the call, in the same order.
    Arrange {
        ops: Vec<Op>,
    },
    Look(Look),
    Highlight {
        element: u64,
    },
}

/// What a look is taken at, besides the screen as a whole.
#[derive(Debug, PartialEq)]
pub(crate) enum Look {
    Screen,
    Document(SurfaceId),
    Near { place: Point, within: f64 },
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
    element: Option<u64>,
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
    near: Option<NearArguments>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NearArguments {
    x: f64,
    y: f64,
    within: Option<f64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HighlightArguments {
    element: u64,
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Step {
    Place { id: String, placement: Value },
    Raise { id: String },
    SetTitle { id: String, title: String },
    Close { id: String },
}

/// Checks the arguments of a call to the tool called `name`.
pub(crate) fn parse(name: &str, arguments: Value) -> Result<Command, String> {
    checked(name, arguments).map_err(|refusal| {
        if refusal.chars().count() > MAX_REFUSAL_CHARS {
            let kept: String = refusal.chars().take(MAX_REFUSAL_CHARS).collect();
            format!("{kept}… (the rest of this message was left out)")
        } else {
            refusal
        }
    })
}

fn checked(name: &str, arguments: Value) -> Result<Command, String> {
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
            if arguments.mode == Mode::Replace && arguments.element.is_some() {
                return Err(
                    "element: only a change made with mode \"amend\" can be about one element. \
                     With \"replace\" the writer never sees the document that element is in, so \
                     leave it out and say in the brief what the new document should show."
                        .to_owned(),
                );
            }
            Ok(Command::Revise {
                id: surface_id("id", arguments.id)?,
                mode: arguments.mode,
                brief: brief(arguments.brief)?,
                element: arguments.element,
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
            Ok(Command::Look(match (arguments.id, arguments.near) {
                (None, None) => Look::Screen,
                (Some(id), None) => Look::Document(surface_id("id", id)?),
                (None, Some(near)) => {
                    let (place, within) = near_place(near)?;
                    Look::Near { place, within }
                }
                (Some(_), Some(_)) => {
                    return Err(
                        "near: give id to read one surface's document or near to learn what is at \
                         a place, not both. A place can be on any surface."
                            .to_owned(),
                    );
                }
            }))
        }
        HIGHLIGHT => {
            let HighlightArguments { element } = object(arguments)?;
            Ok(Command::Highlight { element })
        }
        other => Err(format!(
            "there is no tool called `{}`. The tools are {OPEN_SURFACE}, {REVISE_SURFACE}, \
             {ARRANGE}, {LOOK} and {HIGHLIGHT}.",
            quoted(other)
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
        Step::SetTitle { id, title: name } => Op::SetTitle {
            id: surface_id("id", id)?,
            title: title("title", name)?,
        },
        Step::Close { id } => Op::Close {
            id: surface_id("id", id)?,
        },
    })
}

fn near_place(NearArguments { x, y, within }: NearArguments) -> Result<(Point, f64), String> {
    let place = Point { x, y };
    if !place.is_on_stage() {
        return Err(
            "near: x and y are fractions of the screen and must both be between 0 and 1".to_owned(),
        );
    }
    let within = within.unwrap_or(USUAL_SPREAD);
    if !(0.0..=MAX_SPREAD).contains(&within) {
        return Err(format!(
            "near: within must be between 0 and {MAX_SPREAD}. When you cannot tell where the \
             person points any better than that, ask them."
        ));
    }
    Ok((place, within))
}

fn surface_id(field: &str, id: String) -> Result<SurfaceId, String> {
    let well_formed = !id.is_empty()
        && id.chars().count() <= MAX_ID_CHARS
        && id
            .chars()
            .all(|character| matches!(character, 'a'..='z' | '0'..='9' | '-'));
    if !well_formed {
        return Err(format!(
            "{field}: {:?} is not a surface id. An id is 1 to {MAX_ID_CHARS} lowercase \
             letters, digits and hyphens, such as \"tea-guide\".",
            quoted(&id)
        ));
    }
    SurfaceId::new(id).map_err(|error| format!("{field}: {error}"))
}

/// As much of a name the model made up as a refusal repeats back to it.
fn quoted(name: &str) -> String {
    if name.chars().count() <= MAX_QUOTED_CHARS {
        return name.to_owned();
    }
    let start: String = name.chars().take(MAX_QUOTED_CHARS).collect();
    format!("{start}…")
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
    let Some(members) = placement.as_object() else {
        return Err(format!(
            "{field}: must be an object such as {{\"kind\": \"fullscreen\"}}"
        ));
    };
    if members.get("kind").is_some_and(|kind| kind == "fullscreen") && members.len() > 1 {
        return Err(format!(
            "{field}: a fullscreen placement is {{\"kind\": \"fullscreen\"}} and nothing else. \
             Remove x, y, w and h, or use kind \"region\" to put the surface in a rectangle."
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
    use crate::text::{MAX_TOOL_TURNS_IN_A_ROW, MAX_TOOL_TURNS_SINCE_A_LINE};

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
                element: None,
            })
        );
        assert_eq!(
            parse(
                REVISE_SURFACE,
                json!({ "id": "guide", "mode": "amend", "brief": "Make this one red.", "element": 37 })
            ),
            Ok(Command::Revise {
                id: id("guide"),
                mode: Mode::Amend,
                brief: "Make this one red.".to_owned(),
                element: Some(37),
            })
        );
        assert_eq!(parse(LOOK, json!({})), Ok(Command::Look(Look::Screen)));
        assert_eq!(
            parse(LOOK, json!({ "id": "timer" })),
            Ok(Command::Look(Look::Document(id("timer"))))
        );
        let near = |within| {
            Ok(Command::Look(Look::Near {
                place: Point { x: 0.7, y: 0.0 },
                within,
            }))
        };
        assert_eq!(
            parse(LOOK, json!({ "near": { "x": 0.7, "y": 0 } })),
            near(0.1)
        );
        assert_eq!(
            parse(
                LOOK,
                json!({ "near": { "x": 0.7, "y": 0, "within": 0.25 } })
            ),
            near(0.25)
        );
        assert_eq!(
            parse(HIGHLIGHT, json!({ "element": 37 })),
            Ok(Command::Highlight { element: 37 })
        );
    }

    #[test]
    fn a_place_or_an_element_that_cannot_be_meant_is_refused() {
        let near = |near: Value| refusal(LOOK, json!({ "near": near }));

        assert_eq!(
            near(json!({ "x": 1.2, "y": 0.5 })),
            "near: x and y are fractions of the screen and must both be between 0 and 1"
        );
        assert_eq!(
            near(json!({ "x": 0.5, "y": 0.5, "within": 0.5 })),
            "near: within must be between 0 and 0.4. When you cannot tell where the person points \
             any better than that, ask them."
        );
        assert_eq!(near(json!({ "x": 0.5 })), "arguments: missing field `y`");
        assert_eq!(
            refusal(
                LOOK,
                json!({ "id": "guide", "near": { "x": 0.5, "y": 0.5 } })
            ),
            "near: give id to read one surface's document or near to learn what is at a place, \
             not both. A place can be on any surface."
        );
        assert_eq!(
            refusal(
                REVISE_SURFACE,
                json!({ "id": "guide", "mode": "replace", "brief": "A timer.", "element": 3 })
            ),
            "element: only a change made with mode \"amend\" can be about one element. With \
             \"replace\" the writer never sees the document that element is in, so leave it out \
             and say in the brief what the new document should show."
        );
        assert_eq!(
            refusal(HIGHLIGHT, json!({ "element": "the red one" })),
            "arguments: invalid type: string \"the red one\", expected u64"
        );
    }

    #[test]
    fn every_step_of_an_arrangement_becomes_one_op_in_order() {
        let command = parse(
            ARRANGE,
            json!({ "ops": [
                { "op": "place", "id": "guide", "placement": { "kind": "fullscreen" } },
                { "op": "raise", "id": "guide" },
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
             arrange, look and highlight."
        );
    }

    #[test]
    fn a_refused_arrangement_says_which_step_was_wrong() {
        let arrange = |ops: Value| refusal(ARRANGE, json!({ "ops": ops }));
        let raise = json!({ "op": "raise", "id": "guide" });

        assert_eq!(arrange(json!([])), "ops: give at least one step");
        assert_eq!(
            arrange(json!([raise, { "op": "move", "id": "guide" }])),
            "ops[1]: unknown variant `move`, expected one of `place`, `raise`, `set_title`, \
             `close`"
        );
        assert_eq!(
            arrange(json!([raise, raise, { "op": "close" }])),
            "ops[2]: missing field `id`"
        );
        // The scene has a focus, but in text mode it would take the keyboard from the one
        // place the person types, so the model is given no way to move it.
        assert_eq!(
            arrange(json!([{ "op": "focus", "id": "guide" }])),
            "ops[0]: unknown variant `focus`, expected one of `place`, `raise`, `set_title`, \
             `close`"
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
            "ops[1]: placement: a fullscreen placement is {\"kind\": \"fullscreen\"} and nothing \
             else. Remove x, y, w and h, or use kind \"region\" to put the surface in a rectangle."
        );
        assert_eq!(
            arrange(json!([{ "op": "open", "surface": {} }])),
            "ops[0]: unknown variant `open`, expected one of `place`, `raise`, `set_title`, \
             `close`"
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

    #[test]
    fn a_refusal_repeats_only_the_start_of_what_the_model_made_up() {
        let long = "x".repeat(100_000);
        let start = "x".repeat(40);

        assert_eq!(
            refusal(LOOK, json!({ "id": long })),
            format!(
                "id: \"{start}…\" is not a surface id. An id is 1 to 40 lowercase letters, \
                 digits and hyphens, such as \"tea-guide\"."
            )
        );
        assert_eq!(
            refusal(&long, json!({})),
            format!(
                "there is no tool called `{start}…`. The tools are open_surface, \
                 revise_surface, arrange, look and highlight."
            )
        );
        let mut arguments = serde_json::Map::new();
        arguments.insert(long, json!(1));
        let unknown_field = refusal(LOOK, Value::Object(arguments));
        assert!(
            unknown_field.starts_with("arguments: unknown field `xxxx")
                && unknown_field.ends_with("… (the rest of this message was left out)")
                && unknown_field.chars().count() < 700,
            "{} characters",
            unknown_field.chars().count()
        );
    }

    /// The properties of the arguments of the tool called `name`, as the model is told them.
    fn properties(name: &str) -> Value {
        let tool = tools().into_iter().find(|tool| tool.name == name).unwrap();
        tool.parameters["properties"].clone()
    }

    #[test]
    fn the_limits_that_are_enforced_are_the_ones_the_model_is_told() {
        let open = |change: &dyn Fn(&mut Value)| {
            let mut arguments = json!({
                "id": "guide",
                "title": "Guide",
                "brief": "Five steps.",
                "placement": { "kind": "fullscreen" }
            });
            change(&mut arguments);
            parse(OPEN_SURFACE, arguments)
        };
        let told = properties(OPEN_SURFACE);

        for (field, limit) in [("id", 40), ("title", 80), ("brief", 8_000)] {
            assert_eq!(told[field]["maxLength"], limit, "{field}");
            let description = told[field]["description"].as_str().unwrap();
            assert!(
                description.contains(&format!("at most {limit} characters")),
                "{field}: {description}"
            );
            assert!(
                open(&|arguments| arguments[field] = json!("x".repeat(limit))).is_ok(),
                "{field} at its limit"
            );
            assert!(
                open(&|arguments| arguments[field] = json!("x".repeat(limit + 1))).is_err(),
                "{field} past its limit"
            );
        }
        assert_eq!(properties(REVISE_SURFACE)["brief"]["maxLength"], 8_000);
        assert_eq!(properties(ARRANGE)["ops"]["maxItems"], 32);

        let described = |name: &str| {
            let tool = tools().into_iter().find(|tool| tool.name == name).unwrap();
            tool.description
        };
        assert!(described(OPEN_SURFACE).contains("at most 8 surfaces"));
        assert!(
            described(ARRANGE)
                .contains("at 80% or less, or at 125% or more, of the width or height")
        );
        assert_eq!(MIN_REFIT_PERCENT, 20);
        assert!(described(LOOK).contains("longer than 24000 characters"));
        let near = properties(LOOK)["near"].clone();
        assert_eq!(near["properties"]["within"]["maximum"], json!(MAX_SPREAD));
        let within = near["description"].as_str().unwrap();
        assert!(within.contains("0.1 when you leave it out") && within.contains("at most 0.4"));
        assert_eq!((USUAL_SPREAD, MAX_SPREAD), (0.1, 0.4));
        assert!(FRONT_INSTRUCTIONS.contains("at most 8000 characters"));
        assert!(FRONT_INSTRUCTIONS.contains("at most 8 surfaces"));
        assert!(FRONT_INSTRUCTIONS.contains("at most 8 turns of calls in a row"));
        assert!(
            FRONT_INSTRUCTIONS
                .contains("at most 32 turns of calls between two things the person says")
        );
        assert_eq!(
            (MAX_SURFACES, MAX_LOOK_CHARS, MAX_BRIEF_CHARS),
            (8, 24_000, 8_000)
        );
        assert_eq!(
            (MAX_TOOL_TURNS_IN_A_ROW, MAX_TOOL_TURNS_SINCE_A_LINE),
            (8, 32)
        );
    }
}
