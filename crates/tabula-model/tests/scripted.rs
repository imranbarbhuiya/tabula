use tabula_model::{
    Message, Model, ModelError, Request, ResponseStream, ScriptedModel, StopReason, StreamItem,
    Usage,
};

fn request(text: &str) -> Request {
    Request {
        system: "Be brief.".to_owned(),
        messages: vec![Message::user(text)],
        tools: Vec::new(),
        max_output_tokens: 256,
    }
}

fn reply(text: &str) -> Vec<StreamItem> {
    vec![
        StreamItem::TextDelta(text.to_owned()),
        StreamItem::Finish {
            stop_reason: StopReason::EndTurn,
            usage: Usage {
                input_tokens: 3,
                output_tokens: 1,
            },
        },
    ]
}

async fn collect(mut stream: ResponseStream) -> Vec<StreamItem> {
    let mut items = Vec::new();
    while let Some(item) = stream.next_item().await {
        items.push(item.expect("a scripted response never fails"));
    }
    items
}

#[tokio::test]
async fn canned_responses_are_played_in_order() {
    let model = ScriptedModel::new([reply("first"), reply("second")]);

    let first = model.stream(request("one")).await.unwrap();
    let second = model.stream(request("two")).await.unwrap();

    assert_eq!(collect(second).await, reply("second"));
    assert_eq!(collect(first).await, reply("first"));
}

#[tokio::test]
async fn every_request_is_recorded() {
    let model = ScriptedModel::new([reply("first"), reply("second")]);
    let handle = model.clone();

    model.stream(request("one")).await.unwrap();
    model.stream(request("two")).await.unwrap();

    assert_eq!(handle.requests(), [request("one"), request("two")]);
}

#[tokio::test]
async fn an_empty_queue_is_an_error_and_the_request_is_still_recorded() {
    let model = ScriptedModel::new([reply("only")]);
    model.stream(request("one")).await.unwrap();

    let error = model.stream(request("two")).await.unwrap_err();

    assert!(matches!(error, ModelError::ScriptExhausted));
    assert!(!error.is_retryable());
    assert_eq!(model.requests(), [request("one"), request("two")]);
    assert!(matches!(
        ScriptedModel::default().stream(request("three")).await,
        Err(ModelError::ScriptExhausted)
    ));
}

#[tokio::test]
async fn a_response_can_be_empty_or_stop_short_of_a_finish() {
    let model = ScriptedModel::new([Vec::new(), vec![StreamItem::TextDelta("cut".to_owned())]]);

    let empty = model.stream(request("one")).await.unwrap();
    let short = model.stream(request("two")).await.unwrap();

    assert_eq!(collect(empty).await, []);
    assert_eq!(
        collect(short).await,
        [StreamItem::TextDelta("cut".to_owned())]
    );
}

#[tokio::test]
async fn a_stream_can_be_read_on_another_task() {
    let model = ScriptedModel::new([reply("first")]);
    let stream = model.stream(request("one")).await.unwrap();

    let items = tokio::spawn(collect(stream)).await.unwrap();

    assert_eq!(items, reply("first"));
}
