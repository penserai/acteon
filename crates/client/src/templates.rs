/// Pagination shared by template and profile discovery. Preserve these values
/// when following `next_cursor`, including after an empty page.
#[derive(Debug, Default, Clone, serde::Serialize)]
pub struct TemplateQuery {
    /// Maximum results (1..=100).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
    /// Results to skip across pages.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub offset: Option<usize>,
    /// Opaque continuation from the previous response.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
}

use serde::{Deserialize, Serialize};

use crate::dispatch::ErrorResponse;
use crate::{ActeonClient, Error};

/// A reusable `MiniJinja` template stored in the system.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TemplateInfo {
    /// Unique template ID.
    pub id: String,
    /// Template name (unique within namespace + tenant scope).
    pub name: String,
    /// Namespace this template belongs to.
    pub namespace: String,
    /// Tenant this template belongs to.
    pub tenant: String,
    /// Raw `MiniJinja` template content.
    pub content: String,
    /// Optional human-readable description.
    #[serde(default)]
    pub description: Option<String>,
    /// When this template was created.
    pub created_at: String,
    /// When this template was last updated.
    pub updated_at: String,
    /// Arbitrary key-value labels.
    #[serde(default)]
    pub labels: Option<std::collections::HashMap<String, String>>,
}

/// A template profile that maps payload fields to template content.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TemplateProfileInfo {
    /// Unique profile ID.
    pub id: String,
    /// Profile name (unique within namespace + tenant scope).
    pub name: String,
    /// Namespace this profile belongs to.
    pub namespace: String,
    /// Tenant this profile belongs to.
    pub tenant: String,
    /// Field-to-template mappings.
    pub fields: std::collections::HashMap<String, serde_json::Value>,
    /// Optional human-readable description.
    #[serde(default)]
    pub description: Option<String>,
    /// When this profile was created.
    pub created_at: String,
    /// When this profile was last updated.
    pub updated_at: String,
    /// Arbitrary key-value labels.
    #[serde(default)]
    pub labels: Option<std::collections::HashMap<String, String>>,
}

/// Request to create a new template.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateTemplateRequest {
    /// Template name.
    pub name: String,
    /// Raw `MiniJinja` template content.
    pub content: String,
    /// Optional human-readable description.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Arbitrary key-value labels.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub labels: Option<std::collections::HashMap<String, String>>,
}

/// Request to update an existing template.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct UpdateTemplateRequest {
    /// Updated template content.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    /// Updated description.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Updated labels.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub labels: Option<std::collections::HashMap<String, String>>,
}

/// Request to create a new template profile.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateProfileRequest {
    /// Profile name.
    pub name: String,
    /// Field-to-template mappings.
    pub fields: std::collections::HashMap<String, serde_json::Value>,
    /// Optional human-readable description.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Arbitrary key-value labels.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub labels: Option<std::collections::HashMap<String, String>>,
}

/// Request to update an existing template profile.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct UpdateProfileRequest {
    /// Updated field-to-template mappings.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fields: Option<std::collections::HashMap<String, serde_json::Value>>,
    /// Updated description.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Updated labels.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub labels: Option<std::collections::HashMap<String, String>>,
}

/// Response from listing templates.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ListTemplatesResponse {
    /// List of templates.
    pub templates: Vec<TemplateInfo>,
    /// Number of results in this page.
    pub count: usize,
    /// Continuation, including after an empty page.
    #[serde(default)]
    pub next_cursor: Option<String>,
    /// Entries examined in this page.
    #[serde(default)]
    pub examined: usize,
    /// Whether legacy index migration is advancing.
    #[serde(default)]
    pub index_migration: bool,
}

/// Response from listing template profiles.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ListProfilesResponse {
    /// List of template profiles.
    pub profiles: Vec<TemplateProfileInfo>,
    /// Number of results in this page.
    pub count: usize,
    /// Continuation, including after an empty page.
    #[serde(default)]
    pub next_cursor: Option<String>,
    /// Entries examined in this page.
    #[serde(default)]
    pub examined: usize,
    /// Whether legacy index migration is advancing.
    #[serde(default)]
    pub index_migration: bool,
}

/// Request to render a template preview.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RenderPreviewRequest {
    /// Profile name to render.
    pub profile: String,
    /// Payload variables to use for rendering.
    pub payload: serde_json::Value,
}

/// Response from rendering a template preview.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RenderPreviewResponse {
    /// Rendered output keyed by field name.
    pub rendered: std::collections::HashMap<String, String>,
}

impl ActeonClient {
    /// Create a new template.
    pub async fn create_template(
        &self,
        req: &CreateTemplateRequest,
    ) -> Result<TemplateInfo, Error> {
        let url = format!("{}/v1/templates", self.base_url);

        let response = self
            .add_auth(self.client.post(&url))
            .json(req)
            .send()
            .await
            .map_err(|e| Error::Connection(e.to_string()))?;

        if response.status().is_success() {
            let result = response
                .json::<TemplateInfo>()
                .await
                .map_err(|e| Error::Deserialization(e.to_string()))?;
            Ok(result)
        } else {
            let error = response
                .json::<ErrorResponse>()
                .await
                .map_err(|e| Error::Deserialization(e.to_string()))?;
            Err(Error::Api {
                code: error.code,
                message: error.message,
                retryable: error.retryable,
            })
        }
    }

    /// List templates, within the authenticated credential context.
    pub async fn list_templates(&self) -> Result<ListTemplatesResponse, Error> {
        self.list_templates_page(&TemplateQuery::default()).await
    }

    /// Fetch one bounded page; follow continuation even when empty.
    pub async fn list_templates_page(
        &self,
        query: &TemplateQuery,
    ) -> Result<ListTemplatesResponse, Error> {
        let url = format!("{}/v1/templates", self.base_url);

        let response = self
            .add_auth(self.client.get(&url))
            .query(query)
            .send()
            .await
            .map_err(|e| Error::Connection(e.to_string()))?;

        if response.status().is_success() {
            let result = response
                .json::<ListTemplatesResponse>()
                .await
                .map_err(|e| Error::Deserialization(e.to_string()))?;
            Ok(result)
        } else {
            Err(Error::Http {
                status: response.status().as_u16(),
                message: "Failed to list templates".to_string(),
            })
        }
    }

    /// Get a single template by ID.
    ///
    /// Returns `None` if not found.
    pub async fn get_template(&self, id: &str) -> Result<Option<TemplateInfo>, Error> {
        let encoded_id = crate::encode_path_segment(id)?;
        let url = format!("{}/v1/templates/{encoded_id}", self.base_url);

        let response = self
            .add_auth(self.client.get(&url))
            .send()
            .await
            .map_err(|e| Error::Connection(e.to_string()))?;

        if response.status().is_success() {
            let result = response
                .json::<TemplateInfo>()
                .await
                .map_err(|e| Error::Deserialization(e.to_string()))?;
            Ok(Some(result))
        } else if response.status() == reqwest::StatusCode::NOT_FOUND {
            Ok(None)
        } else {
            Err(Error::Http {
                status: response.status().as_u16(),
                message: format!("Failed to get template: {id}"),
            })
        }
    }

    /// Update a template.
    pub async fn update_template(
        &self,
        id: &str,
        update: &UpdateTemplateRequest,
    ) -> Result<TemplateInfo, Error> {
        let encoded_id = crate::encode_path_segment(id)?;
        let url = format!("{}/v1/templates/{encoded_id}", self.base_url);

        let response = self
            .add_auth(self.client.put(&url))
            .json(update)
            .send()
            .await
            .map_err(|e| Error::Connection(e.to_string()))?;

        if response.status().is_success() {
            let result = response
                .json::<TemplateInfo>()
                .await
                .map_err(|e| Error::Deserialization(e.to_string()))?;
            Ok(result)
        } else if response.status() == reqwest::StatusCode::NOT_FOUND {
            Err(Error::Http {
                status: 404,
                message: format!("Template not found: {id}"),
            })
        } else {
            let error = response
                .json::<ErrorResponse>()
                .await
                .map_err(|e| Error::Deserialization(e.to_string()))?;
            Err(Error::Api {
                code: error.code,
                message: error.message,
                retryable: error.retryable,
            })
        }
    }

    /// Delete a template.
    pub async fn delete_template(&self, id: &str) -> Result<(), Error> {
        let encoded_id = crate::encode_path_segment(id)?;
        let url = format!("{}/v1/templates/{encoded_id}", self.base_url);

        let response = self
            .add_auth(self.client.delete(&url))
            .send()
            .await
            .map_err(|e| Error::Connection(e.to_string()))?;

        if response.status() == reqwest::StatusCode::NO_CONTENT {
            Ok(())
        } else if response.status() == reqwest::StatusCode::NOT_FOUND {
            Err(Error::Http {
                status: 404,
                message: format!("Template not found: {id}"),
            })
        } else {
            Err(Error::Http {
                status: response.status().as_u16(),
                message: "Failed to delete template".to_string(),
            })
        }
    }

    /// Create a new template profile.
    pub async fn create_profile(
        &self,
        req: &CreateProfileRequest,
    ) -> Result<TemplateProfileInfo, Error> {
        let url = format!("{}/v1/templates/profiles", self.base_url);

        let response = self
            .add_auth(self.client.post(&url))
            .json(req)
            .send()
            .await
            .map_err(|e| Error::Connection(e.to_string()))?;

        if response.status().is_success() {
            let result = response
                .json::<TemplateProfileInfo>()
                .await
                .map_err(|e| Error::Deserialization(e.to_string()))?;
            Ok(result)
        } else {
            let error = response
                .json::<ErrorResponse>()
                .await
                .map_err(|e| Error::Deserialization(e.to_string()))?;
            Err(Error::Api {
                code: error.code,
                message: error.message,
                retryable: error.retryable,
            })
        }
    }

    /// List template profiles, within the authenticated credential context.
    pub async fn list_profiles(&self) -> Result<ListProfilesResponse, Error> {
        self.list_profiles_page(&TemplateQuery::default()).await
    }

    /// Fetch one bounded page; follow continuation even when empty.
    pub async fn list_profiles_page(
        &self,
        query: &TemplateQuery,
    ) -> Result<ListProfilesResponse, Error> {
        let url = format!("{}/v1/templates/profiles", self.base_url);

        let response = self
            .add_auth(self.client.get(&url))
            .query(query)
            .send()
            .await
            .map_err(|e| Error::Connection(e.to_string()))?;

        if response.status().is_success() {
            let result = response
                .json::<ListProfilesResponse>()
                .await
                .map_err(|e| Error::Deserialization(e.to_string()))?;
            Ok(result)
        } else {
            Err(Error::Http {
                status: response.status().as_u16(),
                message: "Failed to list template profiles".to_string(),
            })
        }
    }

    /// Get a single template profile by ID.
    ///
    /// Returns `None` if not found.
    pub async fn get_profile(&self, id: &str) -> Result<Option<TemplateProfileInfo>, Error> {
        let encoded_id = crate::encode_path_segment(id)?;
        let url = format!("{}/v1/templates/profiles/{encoded_id}", self.base_url);

        let response = self
            .add_auth(self.client.get(&url))
            .send()
            .await
            .map_err(|e| Error::Connection(e.to_string()))?;

        if response.status().is_success() {
            let result = response
                .json::<TemplateProfileInfo>()
                .await
                .map_err(|e| Error::Deserialization(e.to_string()))?;
            Ok(Some(result))
        } else if response.status() == reqwest::StatusCode::NOT_FOUND {
            Ok(None)
        } else {
            Err(Error::Http {
                status: response.status().as_u16(),
                message: format!("Failed to get template profile: {id}"),
            })
        }
    }

    /// Update a template profile.
    pub async fn update_profile(
        &self,
        id: &str,
        update: &UpdateProfileRequest,
    ) -> Result<TemplateProfileInfo, Error> {
        let encoded_id = crate::encode_path_segment(id)?;
        let url = format!("{}/v1/templates/profiles/{encoded_id}", self.base_url);

        let response = self
            .add_auth(self.client.put(&url))
            .json(update)
            .send()
            .await
            .map_err(|e| Error::Connection(e.to_string()))?;

        if response.status().is_success() {
            let result = response
                .json::<TemplateProfileInfo>()
                .await
                .map_err(|e| Error::Deserialization(e.to_string()))?;
            Ok(result)
        } else if response.status() == reqwest::StatusCode::NOT_FOUND {
            Err(Error::Http {
                status: 404,
                message: format!("Template profile not found: {id}"),
            })
        } else {
            let error = response
                .json::<ErrorResponse>()
                .await
                .map_err(|e| Error::Deserialization(e.to_string()))?;
            Err(Error::Api {
                code: error.code,
                message: error.message,
                retryable: error.retryable,
            })
        }
    }

    /// Delete a template profile.
    pub async fn delete_profile(&self, id: &str) -> Result<(), Error> {
        let encoded_id = crate::encode_path_segment(id)?;
        let url = format!("{}/v1/templates/profiles/{encoded_id}", self.base_url);

        let response = self
            .add_auth(self.client.delete(&url))
            .send()
            .await
            .map_err(|e| Error::Connection(e.to_string()))?;

        if response.status() == reqwest::StatusCode::NO_CONTENT {
            Ok(())
        } else if response.status() == reqwest::StatusCode::NOT_FOUND {
            Err(Error::Http {
                status: 404,
                message: format!("Template profile not found: {id}"),
            })
        } else {
            Err(Error::Http {
                status: response.status().as_u16(),
                message: "Failed to delete template profile".to_string(),
            })
        }
    }

    /// Render a template preview using the given profile and payload.
    pub async fn render_preview(
        &self,
        req: &RenderPreviewRequest,
    ) -> Result<RenderPreviewResponse, Error> {
        let url = format!("{}/v1/templates/render", self.base_url);

        let response = self
            .add_auth(self.client.post(&url))
            .json(req)
            .send()
            .await
            .map_err(|e| Error::Connection(e.to_string()))?;

        if response.status().is_success() {
            let result = response
                .json::<RenderPreviewResponse>()
                .await
                .map_err(|e| Error::Deserialization(e.to_string()))?;
            Ok(result)
        } else {
            let error = response
                .json::<ErrorResponse>()
                .await
                .map_err(|e| Error::Deserialization(e.to_string()))?;
            Err(Error::Api {
                code: error.code,
                message: error.message,
                retryable: error.retryable,
            })
        }
    }
}
