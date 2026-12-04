use acteon_ops::OpsClient;
use acteon_ops::acteon_client::{
    CreateProfileRequest, CreateTemplateRequest, RenderPreviewRequest, UpdateProfileRequest,
    UpdateTemplateRequest,
};
use clap::{Args, Subcommand};
use tracing::{info, warn};

use crate::OutputFormat;

#[derive(Args, Debug)]
pub struct TemplatesArgs {
    #[command(subcommand)]
    pub command: TemplatesCommand,
}

#[derive(Subcommand, Debug)]
pub enum TemplatesCommand {
    /// List templates.
    List {
        /// Maximum results per page (1..=100).
        #[arg(long, default_value_t = 100)]
        limit: usize,
        /// Results to skip across pages; keep unchanged with cursor.
        #[arg(long, default_value_t = 0)]
        offset: usize,
        /// Continue even after an empty page.
        #[arg(long)]
        cursor: Option<String>,
    },
    /// Get a template by ID.
    Get {
        /// Template ID.
        id: String,
    },
    /// Create a template.
    Create {
        /// JSON data (string or @file path).
        #[arg(long)]
        data: String,
    },
    /// Update a template.
    Update {
        /// Template ID.
        id: String,
        /// JSON data (string or @file path).
        #[arg(long)]
        data: String,
    },
    /// Delete a template.
    Delete {
        /// Template ID.
        id: String,
    },
    /// Manage template profiles.
    Profiles(ProfilesArgs),
    /// Render a template preview.
    Render {
        /// JSON data (string or @file path).
        #[arg(long)]
        data: String,
    },
}

#[derive(Args, Debug)]
pub struct ProfilesArgs {
    #[command(subcommand)]
    pub command: ProfilesCommand,
}

#[derive(Subcommand, Debug)]
pub enum ProfilesCommand {
    /// List template profiles.
    List {
        /// Maximum results per page (1..=100).
        #[arg(long, default_value_t = 100)]
        limit: usize,
        /// Results to skip across pages; keep unchanged with cursor.
        #[arg(long, default_value_t = 0)]
        offset: usize,
        /// Continue even after an empty page.
        #[arg(long)]
        cursor: Option<String>,
    },
    /// Get a template profile by ID.
    Get {
        /// Profile ID.
        id: String,
    },
    /// Create a template profile.
    Create {
        /// JSON data (string or @file path).
        #[arg(long)]
        data: String,
    },
    /// Update a template profile.
    Update {
        /// Profile ID.
        id: String,
        /// JSON data (string or @file path).
        #[arg(long)]
        data: String,
    },
    /// Delete a template profile.
    Delete {
        /// Profile ID.
        id: String,
    },
}

fn parse_json_data(input: &str) -> anyhow::Result<serde_json::Value> {
    if let Some(path) = input.strip_prefix('@') {
        let content = std::fs::read_to_string(path)?;
        Ok(serde_json::from_str(&content)?)
    } else {
        Ok(serde_json::from_str(input)?)
    }
}

#[allow(clippy::too_many_lines)]
pub async fn run(
    ops: &OpsClient,
    args: &TemplatesArgs,
    format: &OutputFormat,
) -> anyhow::Result<()> {
    match &args.command {
        TemplatesCommand::List {
            limit,
            offset,
            cursor,
        } => {
            let resp = ops
                .list_templates_page(&acteon_ops::acteon_client::TemplateQuery {
                    limit: Some(*limit),
                    offset: Some(*offset),
                    cursor: cursor.clone(),
                })
                .await?;
            match format {
                OutputFormat::Json => {
                    info!("{}", serde_json::to_string_pretty(&resp)?);
                }
                OutputFormat::Text => {
                    info!(
                        count = resp.count,
                        examined = resp.examined,
                        index_migration = resp.index_migration,
                        "Templates page"
                    );
                    if let Some(cursor) = &resp.next_cursor {
                        info!(cursor = %cursor, "Continue with --cursor, preserving --limit and --offset");
                    }
                    for t in &resp.templates {
                        let desc = t.description.as_deref().unwrap_or("");
                        info!(
                            id = %&t.id[..8.min(t.id.len())],
                            name = %t.name,
                            namespace = %t.namespace,
                            tenant = %t.tenant,
                            description = %desc,
                            "Template"
                        );
                    }
                }
            }
        }
        TemplatesCommand::Get { id } => {
            let resp = ops.get_template(id).await?;
            match resp {
                Some(t) => match format {
                    OutputFormat::Json => {
                        info!("{}", serde_json::to_string_pretty(&t)?);
                    }
                    OutputFormat::Text => {
                        info!(id = %t.id, "Template details");
                        info!(name = %t.name, "  Name");
                        info!(namespace = %t.namespace, "  Namespace");
                        info!(tenant = %t.tenant, "  Tenant");
                        if let Some(ref desc) = t.description {
                            info!(description = %desc, "  Desc");
                        }
                        info!(content = %t.content, "  Content");
                    }
                },
                None => {
                    warn!(id = %id, "Template not found");
                }
            }
        }
        TemplatesCommand::Create { data } => {
            let value = parse_json_data(data)?;
            let req: CreateTemplateRequest = serde_json::from_value(value)?;
            let resp = ops.create_template(&req).await?;
            match format {
                OutputFormat::Json => {
                    info!("{}", serde_json::to_string_pretty(&resp)?);
                }
                OutputFormat::Text => {
                    info!(id = %resp.id, name = %resp.name, "Created template");
                }
            }
        }
        TemplatesCommand::Update { id, data } => {
            let value = parse_json_data(data)?;
            let req: UpdateTemplateRequest = serde_json::from_value(value)?;
            let resp = ops.update_template(id, &req).await?;
            match format {
                OutputFormat::Json => {
                    info!("{}", serde_json::to_string_pretty(&resp)?);
                }
                OutputFormat::Text => {
                    info!(id = %resp.id, "Updated template");
                }
            }
        }
        TemplatesCommand::Delete { id } => {
            ops.delete_template(id).await?;
            info!(id = %id, "Template deleted");
        }
        TemplatesCommand::Profiles(profiles_args) => {
            run_profiles(ops, profiles_args, format).await?;
        }
        TemplatesCommand::Render { data } => {
            let value = parse_json_data(data)?;
            let req: RenderPreviewRequest = serde_json::from_value(value)?;
            let resp = ops.render_preview(&req).await?;
            match format {
                OutputFormat::Json => {
                    info!("{}", serde_json::to_string_pretty(&resp)?);
                }
                OutputFormat::Text => {
                    info!("Rendered fields:");
                    for (field, content) in &resp.rendered {
                        info!(field = %field, content = %content, "  Rendered field");
                    }
                }
            }
        }
    }
    Ok(())
}

async fn run_profiles(
    ops: &OpsClient,
    args: &ProfilesArgs,
    format: &OutputFormat,
) -> anyhow::Result<()> {
    match &args.command {
        ProfilesCommand::List {
            limit,
            offset,
            cursor,
        } => {
            let resp = ops
                .list_profiles_page(&acteon_ops::acteon_client::TemplateQuery {
                    limit: Some(*limit),
                    offset: Some(*offset),
                    cursor: cursor.clone(),
                })
                .await?;
            match format {
                OutputFormat::Json => {
                    info!("{}", serde_json::to_string_pretty(&resp)?);
                }
                OutputFormat::Text => {
                    info!(
                        count = resp.count,
                        examined = resp.examined,
                        index_migration = resp.index_migration,
                        "Profiles page"
                    );
                    if let Some(cursor) = &resp.next_cursor {
                        info!(cursor = %cursor, "Continue with --cursor, preserving --limit and --offset");
                    }
                    for p in &resp.profiles {
                        let desc = p.description.as_deref().unwrap_or("");
                        info!(
                            id = %&p.id[..8.min(p.id.len())],
                            name = %p.name,
                            namespace = %p.namespace,
                            tenant = %p.tenant,
                            fields = p.fields.len(),
                            description = %desc,
                            "Profile"
                        );
                    }
                }
            }
        }
        ProfilesCommand::Get { id } => {
            let resp = ops.get_profile(id).await?;
            match resp {
                Some(p) => match format {
                    OutputFormat::Json => {
                        info!("{}", serde_json::to_string_pretty(&p)?);
                    }
                    OutputFormat::Text => {
                        info!(id = %p.id, "Profile details");
                        info!(name = %p.name, "  Name");
                        info!(namespace = %p.namespace, "  Namespace");
                        info!(tenant = %p.tenant, "  Tenant");
                        info!(fields = p.fields.len(), "  Fields");
                        if let Some(ref desc) = p.description {
                            info!(description = %desc, "  Desc");
                        }
                    }
                },
                None => {
                    warn!(id = %id, "Profile not found");
                }
            }
        }
        ProfilesCommand::Create { data } => {
            let value = parse_json_data(data)?;
            let req: CreateProfileRequest = serde_json::from_value(value)?;
            let resp = ops.create_profile(&req).await?;
            match format {
                OutputFormat::Json => {
                    info!("{}", serde_json::to_string_pretty(&resp)?);
                }
                OutputFormat::Text => {
                    info!(id = %resp.id, name = %resp.name, "Created profile");
                }
            }
        }
        ProfilesCommand::Update { id, data } => {
            let value = parse_json_data(data)?;
            let req: UpdateProfileRequest = serde_json::from_value(value)?;
            let resp = ops.update_profile(id, &req).await?;
            match format {
                OutputFormat::Json => {
                    info!("{}", serde_json::to_string_pretty(&resp)?);
                }
                OutputFormat::Text => {
                    info!(id = %resp.id, "Updated profile");
                }
            }
        }
        ProfilesCommand::Delete { id } => {
            ops.delete_profile(id).await?;
            info!(id = %id, "Profile deleted");
        }
    }
    Ok(())
}
