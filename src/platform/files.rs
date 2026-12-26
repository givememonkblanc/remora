//! Tenant-isolated `/v1/files` CRUD endpoints.

use crate::{App, error, response};
use axum::{
    body::{Body, to_bytes},
    extract::Request,
    response::Response,
};
use serde::Deserialize;
use serde_json::Value;
use std::sync::Arc;

pub(crate) async fn handle_files(app: &Arc<App>, req: Request, customer: Option<&str>) -> Response {
    let method = req.method().clone();
    let path = req.uri().path().to_owned();
    let owner = customer.unwrap_or("__operator__");
    let scope = customer;

    if method == "GET" && path == "/v1/files" {
        return match app.store.list_files(scope) {
            Ok(data) => response(200, Body::from(data.to_string()), "application/json", None),
            Err((s, c)) => error(s, c, None, false),
        };
    }

    if let Some(rest) = path.strip_prefix("/v1/files/") {
        if method == "GET"
            && let Some(id) = rest.strip_suffix("/content")
            && !id.contains('/')
        {
            return match app.store.get_file_content(id, scope) {
                Ok(bytes) => response(200, Body::from(bytes), "application/octet-stream", None),
                Err((s, c)) => error(s, c, None, false),
            };
        }
        if !rest.contains('/') {
            if method == "GET" {
                return match app.store.get_file(rest, scope) {
                    Ok(data) => {
                        response(200, Body::from(data.to_string()), "application/json", None)
                    }
                    Err((s, c)) => error(s, c, None, false),
                };
            }
            if method == "DELETE" {
                return match app.store.delete_file(rest, scope) {
                    Ok(data) => {
                        response(200, Body::from(data.to_string()), "application/json", None)
                    }
                    Err((s, c)) => error(s, c, None, false),
                };
            }
        }
        return error(404, "unknown_route", None, false);
    }

    if method != "POST" || path != "/v1/files" {
        return error(405, "method_not_allowed", None, false);
    }

    let query = req.uri().query().unwrap_or("").to_owned();
    let content_type = req
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    let Ok(bytes) = to_bytes(req.into_body(), 64 * 1024 * 1024).await else {
        return error(413, "body_too_large", None, false);
    };

    let (filename, purpose, payload): (String, String, Vec<u8>) =
        if content_type.starts_with("application/json") {
            let Ok(v) = serde_json::from_slice::<Value>(&bytes) else {
                return error(400, "invalid_file_upload", None, false);
            };
            let Some(name) = v["filename"].as_str() else {
                return error(400, "invalid_file_upload", None, false);
            };
            let purpose = v["purpose"].as_str().unwrap_or("batch");
            let Some(content) = v["content"].as_str() else {
                return error(400, "invalid_file_upload", None, false);
            };
            (
                name.to_owned(),
                purpose.to_owned(),
                content.as_bytes().to_vec(),
            )
        } else {
            #[derive(Deserialize, Default)]
            struct UploadQuery {
                filename: Option<String>,
                purpose: Option<String>,
            }
            let q: UploadQuery = serde_urlencoded::from_str(&query).unwrap_or_default();
            (
                q.filename.unwrap_or_else(|| "upload.jsonl".into()),
                q.purpose.unwrap_or_else(|| "batch".into()),
                bytes.to_vec(),
            )
        };

    match app.store.create_file(owner, &filename, &purpose, &payload) {
        Ok(data) => response(200, Body::from(data.to_string()), "application/json", None),
        Err((s, c)) => error(s, c, None, false),
    }
}
