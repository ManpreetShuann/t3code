//! Attachment upload, after `attachmentUploadQueue.ts`: `attachments.createUploadUrl` mints a
//! signed path, the bytes are POSTed to it with their content type, and the minted id goes into
//! the `message.dispatch` attachment.

use std::time::Duration;

use serde_json::Value;

use crate::{
    app::logic::attachments::{self, Attachment, Source},
    rpc::Client,
};

const UPLOAD_TIMEOUT: Duration = Duration::from_secs(120);

#[derive(Clone, Debug)]
pub(crate) struct UploadTarget {
    pub(crate) origin: String,
    pub(crate) bearer: String,
}

fn read_bytes(source: &Source) -> Result<Vec<u8>, String> {
    match source {
        Source::Bytes(bytes) => Ok(bytes.clone()),
        Source::Path(path) => std::fs::read(path)
            .map_err(|error| format!("Could not read {}: {error}", path.display())),
    }
}

fn post_body(target: &UploadTarget, relative_url: &str, mime: &str, bytes: Vec<u8>) -> Result<String, String> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(UPLOAD_TIMEOUT))
        .http_status_as_error(false)
        .build()
        .into();
    let response = agent
        .post(format!("{}{relative_url}", target.origin))
        .header("Origin", &target.origin)
        .header("Authorization", format!("Bearer {}", target.bearer))
        .header("Content-Type", mime)
        .send(&bytes[..])
        .map_err(|error| format!("Upload failed: {error}"))?;
    let status = response.status().as_u16();
    if (200..300).contains(&status) {
        response
            .into_body()
            .read_to_string()
            .map_err(|error| format!("Upload failed: {error}"))
    } else {
        Err(format!("Upload rejected ({status})"))
    }
}

fn post(target: &UploadTarget, relative_url: &str, mime: &str, bytes: Vec<u8>) -> Result<(), String> {
    post_body(target, relative_url, mime, bytes).map(|_| ())
}

/// Uploads each attachment and returns the `ChatAttachment` values for the message.
pub(crate) async fn upload_all(
    client: &Client,
    target: &UploadTarget,
    items: &[Attachment],
) -> Result<Vec<Value>, String> {
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let minted = client
            .request("attachments.createUploadUrl", attachments::upload_request(item))
            .recv()
            .await
            .map_err(|error| error.message())?;
        let id = minted["attachmentId"].as_str().ok_or("The server minted no attachment id.")?.to_owned();
        let url = minted["relativeUrl"].as_str().ok_or("The server minted no upload URL.")?.to_owned();
        let bytes = read_bytes(&item.source)?;
        let (sender, receiver) = async_channel::bounded(1);
        let (target, mime) = (target.clone(), item.mime.clone());
        std::thread::spawn(move || {
            let _ = sender.send_blocking(post(&target, &url, &mime, bytes));
        });
        receiver.recv().await.map_err(|_| "The upload stopped.".to_owned())??;
        out.push(attachments::message_attachment(item, &id));
    }
    Ok(out)
}

/// A JSON POST to one of the environment's plain HTTP routes (`/api/auth/...`), which the RPC
/// socket does not carry.
pub(crate) async fn post_json(target: &UploadTarget, path: &str, body: &Value) -> Result<(), String> {
    let (sender, receiver) = async_channel::bounded(1);
    let (target, path, body) = (target.clone(), path.to_owned(), body.to_string());
    std::thread::spawn(move || {
        let _ = sender.send_blocking(post(&target, &path, "application/json", body.into_bytes()));
    });
    receiver.recv().await.map_err(|_| "The request stopped.".to_owned())?
}

/// Like [`post_json`], returning the JSON the route answers with.
pub(crate) async fn post_json_reply(target: &UploadTarget, path: &str, body: &Value) -> Result<Value, String> {
    let (sender, receiver) = async_channel::bounded(1);
    let (target, path, body) = (target.clone(), path.to_owned(), body.to_string());
    std::thread::spawn(move || {
        let reply = post_body(&target, &path, "application/json", body.into_bytes());
        let _ = sender.send_blocking(reply.and_then(|text| {
            serde_json::from_str(&text).map_err(|error| format!("The server's reply was not JSON: {error}"))
        }));
    });
    receiver.recv().await.map_err(|_| "The request stopped.".to_owned())?
}
