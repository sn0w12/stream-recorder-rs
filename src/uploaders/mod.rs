//! Uploader selection built on the `upio` upload library.
//!
//! Every service, its HTTP client, its credential handling and its response
//! parsing live in `upio`. This module only decides which services run, what
//! they are told about the destination folder, and how their readiness is
//! reported at startup.

use serde_json::{Map, Value};
use std::collections::HashMap;
use upio::registry::{UploaderId, build_uploader};
use upio::{
    AuthRequirement, EndpointField, FieldRole, UploadExtra, UploadExtraKind, UploadResult,
    UploaderCapabilities, UploaderEndpointConfig,
};

pub use upio::{UpioError as UploadError, Uploader};

use crate::{config::Config, utils};

/// A service paired with the credentials it should be driven with.
pub type UploaderList = Vec<(upio::BoxedUploader, UploaderEndpointConfig)>;

/// Uploads grouped by service name.
pub type UploadMap = HashMap<String, UploadRecord>;

fn extra_kind_name(kind: UploadExtraKind) -> &'static str {
    match kind {
        UploadExtraKind::Url => "url",
        UploadExtraKind::Text => "text",
    }
}

fn extras_value(extras: &[UploadExtra]) -> Value {
    Value::Array(
        extras
            .iter()
            .map(|extra| {
                let mut map = Map::new();
                map.insert("label".to_string(), Value::String(extra.label.clone()));
                map.insert(
                    "kind".to_string(),
                    Value::String(extra_kind_name(extra.kind).to_string()),
                );
                map.insert("value".to_string(), Value::String(extra.value.clone()));
                Value::Object(map)
            })
            .collect(),
    )
}

/// One file uploaded to a service, with the metadata the service returned.
#[derive(Debug, Clone, Default)]
pub struct UploadPart {
    pub file: String,
    pub urls: Vec<String>,
    pub extras: Vec<UploadExtra>,
    pub raw_response: Option<Value>,
}

/// Every upload part for one service, plus resolved folder information.
#[derive(Debug, Clone, Default)]
pub struct UploadRecord {
    pub folder_id: Option<String>,
    pub urls: Vec<String>,
    pub parts: Vec<UploadPart>,
}

impl UploadRecord {
    pub fn push_result(&mut self, file: String, result: UploadResult) {
        let UploadResult {
            urls,
            extras,
            raw_response,
        } = result;
        self.urls.extend(urls.clone());
        self.parts.push(UploadPart {
            file,
            urls,
            extras,
            raw_response,
        });
    }

    pub fn extras(&self) -> Vec<&UploadExtra> {
        self.parts
            .iter()
            .flat_map(|part| part.extras.iter())
            .collect()
    }

    pub fn extra_value(&self, label: &str) -> Option<&str> {
        self.extra_values(label).into_iter().next()
    }

    pub fn extra_values(&self, label: &str) -> Vec<&str> {
        self.extras()
            .into_iter()
            .filter(|extra| extra.label == label)
            .map(|extra| extra.value.as_str())
            .collect()
    }

    pub fn extra_labels(&self) -> Vec<&str> {
        let mut labels = Vec::new();
        for part in &self.parts {
            for extra in &part.extras {
                if !labels.contains(&extra.label.as_str()) {
                    labels.push(extra.label.as_str());
                }
            }
        }
        labels
    }

    pub fn extras_value(&self) -> Value {
        let mut values = Vec::new();
        for (index, part) in self.parts.iter().enumerate() {
            for extra in &part.extras {
                let mut map = Map::new();
                map.insert("label".to_string(), Value::String(extra.label.clone()));
                map.insert(
                    "kind".to_string(),
                    Value::String(extra_kind_name(extra.kind).to_string()),
                );
                map.insert("value".to_string(), Value::String(extra.value.clone()));
                map.insert("file".to_string(), Value::String(part.file.clone()));
                map.insert("part".to_string(), Value::from(index + 1));
                values.push(Value::Object(map));
            }
        }
        Value::Array(values)
    }

    pub fn raw_responses(&self) -> Vec<Value> {
        self.parts
            .iter()
            .filter_map(|part| part.raw_response.clone())
            .collect()
    }

    pub fn raw_response_value(&self) -> Option<Value> {
        let responses = self.raw_responses();
        match responses.len() {
            0 => None,
            1 => responses.into_iter().next(),
            _ => Some(Value::Array(responses)),
        }
    }

    pub fn parts_value(&self) -> Value {
        Value::Array(
            self.parts
                .iter()
                .map(|part| {
                    let mut map = Map::new();
                    map.insert("file".to_string(), Value::String(part.file.clone()));
                    map.insert(
                        "urls".to_string(),
                        Value::Array(
                            part.urls
                                .iter()
                                .cloned()
                                .map(Value::String)
                                .collect::<Vec<_>>(),
                        ),
                    );
                    map.insert("extras".to_string(), extras_value(&part.extras));
                    if let Some(raw_response) = &part.raw_response {
                        map.insert("raw_response".to_string(), raw_response.clone());
                    }
                    Value::Object(map)
                })
                .collect(),
        )
    }
}

/// Which pass of a recording session an upload belongs to.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UploaderKindFilter {
    All,
    Video,
    Image,
    ImageCapable,
}

impl UploaderKindFilter {
    fn accepts(self, capabilities: UploaderCapabilities) -> bool {
        match self {
            Self::All => true,
            Self::Video => capabilities.video,
            // A service that already receives the recording must not also
            // receive the thumbnail. Both passes write the same
            // `<service>_urls` template key, so the second pass would silently
            // replace the first pass's URLs instead of adding to them.
            Self::Image => capabilities.image && !capabilities.video,
            Self::ImageCapable => capabilities.image,
        }
    }
}

fn endpoint_config(id: UploaderId) -> UploaderEndpointConfig {
    let name = id.name();
    let mut config = UploaderEndpointConfig::default();
    for field in id.def().fields {
        if !field.role.is_credential() {
            continue;
        }
        let key = format!("{}_{}", name, field.field.key());
        if let Some(value) = utils::get_token_by_name(&key) {
            field.field.set(&mut config, Some(value));
        }
    }
    config
}

/// Every enabled service that accepts the requested kind of file and has the
/// credentials it needs. A service missing credentials is skipped, because
/// `upio` reports that at construction time rather than on the first upload.
pub fn build_uploaders(filter: UploaderKindFilter) -> UploaderList {
    let disabled: Vec<String> = Config::get()
        .get_disabled_uploaders()
        .into_iter()
        .map(|name| name.to_lowercase())
        .collect();

    let mut uploaders = UploaderList::new();
    for id in UploaderId::ALL {
        if disabled.contains(&id.name().to_lowercase()) {
            continue;
        }
        if !filter.accepts(id.capabilities()) {
            continue;
        }

        let config = endpoint_config(*id);
        match build_uploader(*id, &config) {
            Ok(uploader) => uploaders.push((uploader, config)),
            Err(error) => eprintln!("{} skipped: {}", id.name(), error),
        }
    }

    uploaders
}

/// How a service's configuration will read on the startup banner.
pub enum UploaderStatus {
    Ready(String),
    MissingCredentials(String),
}

/// Every known service with its credential state. Read-only: unlike
/// `build_uploaders` this never builds an uploader, so printing the banner
/// cannot fail and never contacts a service.
pub fn uploader_statuses() -> Vec<(&'static str, UploaderStatus)> {
    UploaderId::ALL
        .iter()
        .map(|id| (id.name(), status_for(*id, &endpoint_config(*id))))
        .collect()
}

fn status_for(id: UploaderId, config: &UploaderEndpointConfig) -> UploaderStatus {
    let def = id.def();
    let has_account_fields = def.fields.iter().any(|field| {
        field.role == FieldRole::UploadRequired
            && matches!(
                field.field,
                EndpointField::Username | EndpointField::Password
            )
    });
    if has_account_fields {
        let has_username = config
            .username
            .as_deref()
            .is_some_and(|username| !username.trim().is_empty());
        let has_password = config
            .password
            .as_deref()
            .is_some_and(|password| !password.trim().is_empty());
        return match (has_username, has_password) {
            (true, true) => UploaderStatus::Ready("username and password configured".to_string()),
            (true, false) => UploaderStatus::MissingCredentials("password required".to_string()),
            (false, true) => UploaderStatus::MissingCredentials("username required".to_string()),
            (false, false) => {
                UploaderStatus::MissingCredentials("username and password required".to_string())
            }
        };
    }
    if let Some(field) = def.missing_upload_credential(config) {
        return UploaderStatus::MissingCredentials(format!(
            "{} required",
            field.label.to_lowercase()
        ));
    }
    match def.auth_requirement() {
        AuthRequirement::Required => UploaderStatus::Ready("token configured".to_string()),
        AuthRequirement::Optional => {
            let has_optional_token = def
                .fields
                .iter()
                .filter(|field| field.role == FieldRole::UploadOptional)
                .any(|field| field.field.is_set(config));
            if has_optional_token {
                return UploaderStatus::Ready("token configured".to_string());
            }
            let note = match id.name() {
                "gofile" | "filester" => "no token, public limits",
                "fileditch" => "no token, anonymous uploads",
                _ => "no token, optional features limited",
            };
            UploaderStatus::Ready(note.to_string())
        }
        AuthRequirement::None => UploaderStatus::Ready("no credentials required".to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use upio::registry::UploaderId;

    fn uploader_id(name: &str) -> UploaderId {
        UploaderId::from_name(name).expect("test uploader should exist")
    }

    #[test]
    fn image_only_services_serve_the_thumbnail_pass() {
        let goonbox = uploader_id("goonbox").capabilities();
        let bunkr = uploader_id("bunkr").capabilities();

        assert!(UploaderKindFilter::Image.accepts(goonbox));
        assert!(!UploaderKindFilter::Image.accepts(bunkr));
    }

    #[test]
    fn standalone_image_uploads_include_image_capable_services() {
        let goonbox = uploader_id("goonbox").capabilities();
        let bunkr = uploader_id("bunkr").capabilities();

        assert!(UploaderKindFilter::ImageCapable.accepts(goonbox));
        assert!(UploaderKindFilter::ImageCapable.accepts(bunkr));
    }

    #[test]
    fn video_pass_excludes_image_only_services() {
        let goonbox = uploader_id("goonbox").capabilities();
        let bunkr = uploader_id("bunkr").capabilities();

        assert!(UploaderKindFilter::Video.accepts(bunkr));
        assert!(!UploaderKindFilter::Video.accepts(goonbox));
    }

    #[test]
    fn the_all_filter_accepts_every_service() {
        for id in UploaderId::ALL {
            assert!(UploaderKindFilter::All.accepts(id.capabilities()));
        }
    }

    #[test]
    fn service_names_are_unique_and_lower_case() {
        let mut names: Vec<&str> = UploaderId::ALL.iter().map(|id| id.name()).collect();
        let count = names.len();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), count);
        assert!(
            names
                .iter()
                .all(|name| name.chars().all(|c| !c.is_uppercase()))
        );
    }

    #[test]
    fn a_service_missing_its_token_is_reported_as_unconfigured() {
        let config = UploaderEndpointConfig::default();
        assert!(matches!(
            status_for(uploader_id("bunkr"), &config),
            UploaderStatus::MissingCredentials(_)
        ));
        assert!(matches!(
            status_for(uploader_id("fileditch"), &config),
            UploaderStatus::Ready(_)
        ));
    }

    #[test]
    fn an_optional_token_upgrade_changes_the_reported_note() {
        let anonymous = UploaderEndpointConfig::default();
        assert!(matches!(
            status_for(uploader_id("gofile"), &anonymous),
            UploaderStatus::Ready(note) if note.contains("public limits")
        ));

        let authenticated = UploaderEndpointConfig {
            token: Some("t".to_string()),
            ..Default::default()
        };
        assert!(matches!(
            status_for(uploader_id("gofile"), &authenticated),
            UploaderStatus::Ready(note) if note.contains("token configured")
        ));
    }

    #[test]
    fn goonbox_needs_both_halves_of_the_account() {
        let only_username = UploaderEndpointConfig {
            username: Some("u".to_string()),
            ..Default::default()
        };
        assert!(matches!(
            status_for(uploader_id("goonbox"), &only_username),
            UploaderStatus::MissingCredentials(note) if note.contains("password")
        ));

        let complete = UploaderEndpointConfig {
            username: Some("u".to_string()),
            password: Some("p".to_string()),
            ..Default::default()
        };
        assert!(matches!(
            status_for(uploader_id("goonbox"), &complete),
            UploaderStatus::Ready(_)
        ));
    }

    #[test]
    fn upload_records_keep_part_urls_extras_and_raw_responses() {
        let mut record = UploadRecord::default();
        record.push_result(
            "part1.mp4".to_string(),
            UploadResult::new("https://example.com/1")
                .with_link("direct", "https://example.com/direct/1")
                .with_text("file_id", "one")
                .with_raw_response(serde_json::json!({"id": "one"})),
        );
        record.push_result(
            "part2.mp4".to_string(),
            UploadResult::new("https://example.com/2")
                .with_link("direct", "https://example.com/direct/2")
                .with_text("file_id", "two")
                .with_raw_response(serde_json::json!({"id": "two"})),
        );

        assert_eq!(
            record.urls,
            vec!["https://example.com/1", "https://example.com/2"]
        );
        assert_eq!(record.raw_responses().len(), 2);
        assert_eq!(
            record.parts_value()[0]["raw_response"]["id"],
            serde_json::json!("one")
        );
        assert_eq!(
            record.extra_value("direct"),
            Some("https://example.com/direct/1")
        );
        assert_eq!(
            record.extra_values("direct"),
            vec![
                "https://example.com/direct/1",
                "https://example.com/direct/2"
            ]
        );
        assert_eq!(record.extra_values("file_id"), vec!["one", "two"]);
        assert_eq!(record.extra_labels(), vec!["direct", "file_id"]);
        assert_eq!(
            record.parts_value()[0]["extras"][0]["label"],
            serde_json::json!("direct")
        );
    }

    #[test]
    fn every_known_service_has_a_credential_state() {
        for (name, _) in uploader_statuses() {
            assert!(!name.is_empty());
        }
    }
}
