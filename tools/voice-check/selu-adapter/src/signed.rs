//! What Selu's adapter sends, signed: the request with SigV4, every frame
//! wrapped in a signed envelope, an empty signed frame at the end.
//!
//! Differences to the adapter as it stood on 2026-12-19, all of them:
//! - no `Authorization: Bearer`; the request carries a SigV4 signature for
//!   the service `bedrock`, with `x-amz-content-sha256:
//!   STREAMING-AWS4-HMAC-SHA256-EVENTS` among the signed headers;
//! - each event-stream frame is the payload of an outer frame with the
//!   headers `:date` and `:chunk-signature`; each signature is made from
//!   the one before, the first from the request's signature;
//! - the body ends with a signed frame without payload;
//! - the `:` of the model id is written `%3A` in the path, as AWS's own
//!   clients do.

use std::time::{Duration, SystemTime};

use anyhow::{Context, Result, anyhow};
use aws_credential_types::Credentials;
use aws_sigv4::event_stream::{sign_empty_message, sign_message};
use aws_sigv4::http_request::{
    PayloadChecksumKind, SignableBody, SignableRequest, SigningSettings, sign,
};
use aws_sigv4::sign::v4;
use aws_smithy_eventstream::frame::{DecodedFrame, MessageFrameDecoder, write_message_to};
use aws_smithy_runtime_api::client::identity::Identity;
use aws_smithy_types::event_stream::{Header, HeaderValue, Message};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use bytes::{Bytes, BytesMut};
use futures::StreamExt;
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;

use crate::{CHUNK, Clock, Run, finish, tell};

const SERVICE: &str = "bedrock";
const STREAMING_PAYLOAD: &str = "STREAMING-AWS4-HMAC-SHA256-EVENTS";

/// One event as the unsigned frame the adapter builds today.
fn inner(event: &Value) -> Message {
    let payload = json!({ "bytes": STANDARD.encode(event.to_string()) }).to_string();
    Message::new(Bytes::from(payload))
        .add_header(Header::new(
            ":message-type",
            HeaderValue::String("event".into()),
        ))
        .add_header(Header::new(
            ":event-type",
            HeaderValue::String("chunk".into()),
        ))
        .add_header(Header::new(
            ":content-type",
            HeaderValue::String("application/json".into()),
        ))
}

fn bytes_of(message: &Message) -> Result<Bytes> {
    let mut buffer = BytesMut::new();
    write_message_to(message, &mut buffer).map_err(|error| anyhow!("could not frame: {error}"))?;
    Ok(buffer.freeze())
}

fn text_block(prompt: &str, role: &str, interactive: bool, text: &str) -> Vec<Value> {
    let content = uuid::Uuid::new_v4().to_string();
    vec![
        json!({ "event": { "contentStart": {
            "promptName": prompt, "contentName": content, "type": "TEXT",
            "interactive": interactive, "role": role,
            "textInputConfiguration": { "mediaType": "text/plain" }
        }}}),
        json!({ "event": { "textInput": {
            "promptName": prompt, "contentName": content, "content": text
        }}}),
        json!({ "event": { "contentEnd": { "promptName": prompt, "contentName": content }}}),
    ]
}

fn secret(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|value| !value.is_empty())
}

pub async fn run(run: &Run) -> Result<()> {
    let identity: Identity = Credentials::new(
        secret("AWS_ACCESS_KEY_ID").context("no access key in the environment")?,
        secret("AWS_SECRET_ACCESS_KEY").context("no secret access key in the environment")?,
        secret("AWS_SESSION_TOKEN"),
        None,
        "voice-check",
    )
    .into();

    let base = run
        .endpoint
        .clone()
        .unwrap_or_else(|| format!("https://bedrock-runtime.{}.amazonaws.com", run.region));
    let url = format!(
        "{}/model/{}/invoke-with-bidirectional-stream",
        base.trim_end_matches('/'),
        run.model.replace(':', "%3A")
    );
    let host = url
        .split("://")
        .nth(1)
        .and_then(|rest| rest.split('/').next())
        .unwrap_or_default()
        .to_string();

    // The request's signature.
    let mut settings = SigningSettings::default();
    settings.payload_checksum_kind = PayloadChecksumKind::XAmzSha256;
    let params = v4::SigningParams::builder()
        .identity(&identity)
        .region(&run.region)
        .name(SERVICE)
        .time(SystemTime::now())
        .settings(settings)
        .build()
        .map_err(|error| anyhow!("could not prepare signing: {error}"))?
        .into();
    let content_type = "application/vnd.amazon.eventstream";
    let signable = SignableRequest::new(
        "POST",
        url.as_str(),
        [("host", host.as_str()), ("content-type", content_type)].into_iter(),
        SignableBody::Precomputed(STREAMING_PAYLOAD.to_string()),
    )
    .map_err(|error| anyhow!("could not sign the request: {error}"))?;
    let (instructions, seed) = sign(signable, &params)
        .map_err(|error| anyhow!("could not sign the request: {error}"))?
        .into_parts();

    let mut builder = reqwest::Client::builder().connect_timeout(Duration::from_secs(10));
    if base.starts_with("http://") {
        builder = builder.http2_prior_knowledge();
    }
    let client = builder.build()?;
    let mut request = client.post(&url).header("content-type", content_type);
    for (name, value) in instructions.headers() {
        request = request.header(name, value);
    }

    // Events go in here; a task signs them one after another, because each
    // signature needs the one before.
    let (events, mut to_sign) = mpsc::channel::<Option<Value>>(256);
    let (frames, body) = mpsc::channel::<Result<Bytes, std::io::Error>>(256);
    let region = run.region.clone();
    tokio::spawn(async move {
        let mut last = seed;
        while let Some(next) = to_sign.recv().await {
            let params = match v4::SigningParams::builder()
                .identity(&identity)
                .region(&region)
                .name(SERVICE)
                .time(SystemTime::now())
                .settings(())
                .build()
            {
                Ok(params) => params,
                Err(_) => return,
            };
            let signed = match &next {
                Some(event) => sign_message(&inner(event), &last, &params),
                // The end of the body.
                None => sign_empty_message(&last, &params),
            };
            let Ok((message, signature)) = signed.map(|signed| signed.into_parts()) else {
                return;
            };
            last = signature;
            let Ok(bytes) = bytes_of(&message) else {
                return;
            };
            if frames.send(Ok(bytes)).await.is_err() || next.is_none() {
                return;
            }
        }
    });

    let prompt = uuid::Uuid::new_v4().to_string();
    let audio = uuid::Uuid::new_v4().to_string();
    let mut opening = vec![
        json!({ "event": { "sessionStart": {
            "inferenceConfiguration": { "maxTokens": 1024, "topP": 0.9, "temperature": 0.7 },
            "turnDetectionConfiguration": { "endpointingSensitivity": "HIGH" }
        }}}),
        json!({ "event": { "promptStart": {
            "promptName": prompt,
            "textOutputConfiguration": { "mediaType": "text/plain" },
            "audioOutputConfiguration": {
                "mediaType": "audio/lpcm", "sampleRateHertz": 24000, "sampleSizeBits": 16,
                "channelCount": 1, "voiceId": run.voice, "encoding": "base64", "audioType": "SPEECH"
            }
        }}}),
    ];
    opening.extend(text_block(&prompt, "SYSTEM", false, &run.system));
    opening.push(json!({ "event": { "contentStart": {
        "promptName": prompt, "contentName": audio, "type": "AUDIO", "interactive": true,
        "role": "USER",
        "audioInputConfiguration": {
            "mediaType": "audio/lpcm", "sampleRateHertz": 24000, "sampleSizeBits": 16,
            "channelCount": 1, "audioType": "SPEECH", "encoding": "base64"
        }
    }}}));
    if run.speech.is_none() && !run.text.is_empty() {
        opening.extend(text_block(&prompt, "USER", true, &run.text));
    }
    for event in opening {
        events.send(Some(event)).await.ok();
    }

    let response = tokio::time::timeout(
        Duration::from_secs(15),
        request
            .body(reqwest::Body::wrap_stream(ReceiverStream::new(body)))
            .send(),
    )
    .await
    .map_err(|_| anyhow!("AWS did not answer in time"))?
    .map_err(|error| anyhow!("could not reach AWS: {}", error.without_url()))?;

    let status = response.status().as_u16();
    let header = |name: &str| {
        response
            .headers()
            .get(name)
            .and_then(|value| value.to_str().ok())
            .map(str::to_string)
    };
    let (error_type, request_id) = (header("x-amzn-errortype"), header("x-amzn-requestid"));
    if status != 200 {
        let body = response.text().await.unwrap_or_default();
        tell(
            json!({ "type": "refused", "status": status, "error_type": error_type,
            "request_id": request_id, "body": body }),
        );
        return Ok(());
    }
    tell(json!({ "type": "connected", "status": status, "request_id": request_id }));

    // The microphone: the sentence, then silence, in real time.
    let microphone = {
        let (events, prompt, audio) = (events.clone(), prompt.clone(), audio.clone());
        let speech = run.speech.clone().unwrap_or_default();
        tokio::spawn(async move {
            let mut at = 0;
            let mut tick = tokio::time::interval(Duration::from_millis(32));
            loop {
                tick.tick().await;
                let chunk = if at < speech.len() {
                    let end = (at + CHUNK).min(speech.len());
                    let chunk = STANDARD.encode(&speech[at..end]);
                    at = end;
                    chunk
                } else {
                    STANDARD.encode(vec![0u8; CHUNK])
                };
                let event = json!({ "event": { "audioInput": {
                    "promptName": prompt, "contentName": audio, "content": chunk
                }}});
                if events.send(Some(event)).await.is_err() {
                    return;
                }
            }
        })
    };

    let mut clock = Clock::new();
    let mut answer: Vec<u8> = Vec::new();
    let mut decoder = MessageFrameDecoder::new();
    let mut buffer = BytesMut::new();
    // Per block of output: who speaks, and whether it is a plan or final.
    let mut blocks: std::collections::HashMap<String, (String, bool)> = Default::default();
    let mut stream = response.bytes_stream();
    'stream: while let Some(wait) = clock.wait() {
        let Ok(next) = tokio::time::timeout(wait, stream.next()).await else {
            break;
        };
        let chunk = match next {
            Some(Ok(chunk)) => chunk,
            Some(Err(_)) => {
                tell(json!({ "type": "closed", "reason": "connection_lost" }));
                break;
            }
            None => {
                tell(json!({ "type": "closed", "reason": "closed" }));
                break;
            }
        };
        buffer.extend_from_slice(&chunk);
        loop {
            let message = match decoder.decode_frame(&mut buffer) {
                Ok(DecodedFrame::Complete(message)) => message,
                Ok(DecodedFrame::Incomplete) => break,
                Err(_) => {
                    tell(json!({ "type": "closed", "reason": "unreadable_frame" }));
                    break 'stream;
                }
            };
            let header = |name: &str| {
                message
                    .headers()
                    .iter()
                    .find(|header| header.name().as_str() == name)
                    .and_then(|header| match header.value() {
                        HeaderValue::String(value) => Some(value.as_str().to_string()),
                        _ => None,
                    })
            };
            if header(":message-type").as_deref() == Some("exception") {
                tell(json!({ "type": "exception",
                    "error_type": header(":exception-type"),
                    "body": String::from_utf8_lossy(message.payload()) }));
                break 'stream;
            }
            let Some(event) = serde_json::from_slice::<Value>(message.payload().as_ref())
                .ok()
                .and_then(|payload| STANDARD.decode(payload["bytes"].as_str()?).ok())
                .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
            else {
                continue;
            };
            clock.event();
            let event = &event["event"];
            if let Some(start) = event.get("contentStart") {
                let speculative = start["additionalModelFields"]
                    .as_str()
                    .is_some_and(|fields| fields.contains("SPECULATIVE"));
                blocks.insert(
                    start["contentId"].as_str().unwrap_or_default().to_string(),
                    (
                        start["role"].as_str().unwrap_or_default().to_string(),
                        speculative,
                    ),
                );
            } else if let Some(text) = event.get("textOutput") {
                let id = text["contentId"].as_str().unwrap_or_default();
                let content = text["content"].as_str().unwrap_or_default();
                if let Some((role, speculative)) = blocks.get(id)
                    && !content.contains("\"interrupted\"")
                {
                    let who = if role == "USER" { "user" } else { "model" };
                    tell(json!({ "type": "said", "who": who, "text": content,
                        "done": !speculative }));
                }
            } else if let Some(audio) = event.get("audioOutput") {
                if let Ok(pcm) = STANDARD.decode(audio["content"].as_str().unwrap_or_default()) {
                    clock.audio();
                    answer.extend_from_slice(&pcm);
                }
            } else if let Some(usage) = event.get("usageEvent") {
                let total = &usage["details"]["total"];
                tell(json!({ "type": "used",
                    "speech_in": total["input"]["speechTokens"], "text_in": total["input"]["textTokens"],
                    "speech_out": total["output"]["speechTokens"], "text_out": total["output"]["textTokens"] }));
            }
        }
    }

    // Close what was opened, in order, then end the body.
    microphone.abort();
    for event in [
        json!({ "event": { "contentEnd": { "promptName": prompt, "contentName": audio }}}),
        json!({ "event": { "promptEnd": { "promptName": prompt }}}),
        json!({ "event": { "sessionEnd": {} }}),
    ] {
        events.send(Some(event)).await.ok();
    }
    events.send(None).await.ok();
    let _ = tokio::time::timeout(Duration::from_secs(3), async {
        while let Some(Ok(_)) = stream.next().await {}
    })
    .await;
    finish(run, &clock, &answer);
    Ok(())
}
