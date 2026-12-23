use crate::config::{valid_id, valid_region};
use axum::http::HeaderMap;
use serde::Deserialize;
use serde_json::Value;

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub(crate) struct Providers {
    pub only: Option<Vec<String>>,
    pub order: Option<Vec<String>>,
    pub allow_fallbacks: Option<bool>,
}

pub fn local_only(headers: &HeaderMap, configured: bool) -> Result<bool, ()> {
    let mut values = headers.get_all("x-remora-local-only").iter();
    let requested = match values.next().map(|v| v.as_bytes()) {
        None | Some(b"false") => false,
        Some(b"true") => true,
        _ => return Err(()),
    };
    if values.next().is_some() {
        return Err(());
    }
    Ok(configured || requested)
}

pub fn region(headers: &HeaderMap) -> Result<Option<String>, ()> {
    let mut values = headers.get_all("x-remora-region").iter();
    let Some(value) = values.next() else {
        return Ok(None);
    };
    let region = value.to_str().map_err(|_| ())?;
    if values.next().is_some() || !valid_region(region) {
        return Err(());
    }
    Ok(Some(region.to_ascii_lowercase()))
}

pub(crate) fn take_providers(body: &mut Value) -> Option<Providers> {
    let Some(value) = body.as_object_mut()?.remove("provider") else {
        return Some(Providers::default());
    };
    if value.as_object()?.values().any(Value::is_null) {
        return None;
    }
    let providers: Providers = serde_json::from_value(value).ok()?;
    for ids in [&providers.only, &providers.order].into_iter().flatten() {
        if ids.is_empty() || ids.len() > 64 || !ids.iter().all(|id| valid_id(id)) {
            return None;
        }
    }
    Some(providers)
}
