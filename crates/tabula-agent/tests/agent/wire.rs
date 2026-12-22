//! What the front model is told about its tools, pinned: a change to a name, a description or
//! a schema changes how the model behaves, so it should be made on purpose.

use serde_json::Value;
use tabula_agent::{FRONT_INSTRUCTIONS, session_config, tools};

#[test]
fn the_tools_are_told_to_the_model_exactly_as_pinned() {
    let pinned: Value = serde_json::from_str(include_str!("tools.json")).unwrap();

    assert_eq!(serde_json::to_value(tools()).unwrap(), pinned);
}

#[test]
fn the_session_offers_the_tools_under_the_front_instructions() {
    let config = session_config();

    assert_eq!(config.instructions, FRONT_INSTRUCTIONS);
    assert_eq!(config.tools, tools());
    assert_eq!(config.voice, None);
}

#[test]
fn every_tool_takes_an_object_and_refuses_arguments_it_does_not_know() {
    for tool in tools() {
        assert_eq!(tool.parameters["type"], "object", "{}", tool.name);
        assert_eq!(
            tool.parameters["additionalProperties"], false,
            "{}",
            tool.name
        );
    }
}
