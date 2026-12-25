//! Extraction result — port of `ExtractionResult` in `sdk/go/result_scrape.go`.

use serde::Deserialize;

/// Response envelope from `POST /extraction`.
#[derive(Debug, Clone, Deserialize, Default)]
pub struct ExtractionResult {
    /// Extracted data (shape depends on the template/prompt). For an extraction with a webhook, the API's answer instead:
    /// see [`job_uuid()`](Self::job_uuid).
    #[serde(default)]
    pub data: serde_json::Value,
    /// Content type of the extracted data. Empty for an extraction with a webhook.
    #[serde(default)]
    pub content_type: String,
    /// Quality/confidence marker (shape depends on the model).
    #[serde(default)]
    pub data_quality: serde_json::Value,
}

impl ExtractionResult {
    /// Job of an extraction with a webhook, whose extracted data is delivered to the webhook. `None` for any other extraction.
    pub fn job_uuid(&self) -> Option<&str> {
        // A result with a content type is extracted data, not a job.
        if !self.content_type.is_empty() {
            return None;
        }
        self.data["job_uuid"].as_str().filter(|job| !job.is_empty())
    }
}
