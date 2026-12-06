use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use acteon_crypto::MasterKey;
use acteon_gateway::GatewayBuilder;
use acteon_server::config::ActeonConfig;
use tracing::info;

use super::require_decrypt;

/// Register all providers configured in `config.providers` onto `builder`
/// and `execution_providers`.
#[allow(clippy::too_many_lines, clippy::too_many_arguments)]
pub(crate) async fn register_configured_providers(
    mut builder: GatewayBuilder,
    execution_providers: &mut acteon_server::execution_authority::ExecutionProviderRegistry,
    config: &ActeonConfig,
    loaded_outbound_tls: Option<&Arc<acteon_crypto::tls::LoadedTlsClientConfig>>,
    shared_http_client: &reqwest::Client,
    master_key: Option<&MasterKey>,
    #[cfg(feature = "swarm")] swarm_registry_state: &mut Option<
        Arc<acteon_swarm_provider::SwarmRunRegistry>,
    >,
) -> Result<GatewayBuilder, Box<dyn std::error::Error>> {
    // Register providers from config.
    for provider_cfg in &config.providers {
        let mut qualified_webhook = None;
        let provider: std::sync::Arc<dyn acteon_provider::DynProvider> = match provider_cfg
            .provider_type
            .as_str()
        {
            "webhook" => {
                let factory = acteon_server::provider_factory::StaticWebhook::build(
                    provider_cfg,
                    loaded_outbound_tls.cloned(),
                )?;
                let actual = factory.provider();
                qualified_webhook = Some(factory);
                actual
            }
            "log" => std::sync::Arc::new(acteon_provider::LogProvider::new(&provider_cfg.name)),
            "governed-model" => {
                let model = &provider_cfg.model;
                let endpoint = required_model_field(
                    &provider_cfg.name,
                    "model.endpoint",
                    model.endpoint.as_deref(),
                )?;
                let health_endpoint = required_model_field(
                    &provider_cfg.name,
                    "model.health_endpoint",
                    model.health_endpoint.as_deref(),
                )?;
                let lock_file = required_model_field(
                    &provider_cfg.name,
                    "model.lock_file",
                    model.lock_file.as_deref(),
                )?;
                let response_contract = required_model_field(
                    &provider_cfg.name,
                    "model.response_contract",
                    model.response_contract.as_deref(),
                )?;
                let lock_path = std::path::PathBuf::from(lock_file);
                let contracts_root = model.contracts_root.as_ref().map_or_else(
                    || {
                        lock_path
                            .parent()
                            .unwrap_or_else(|| Path::new("."))
                            .to_owned()
                    },
                    std::path::PathBuf::from,
                );
                let max_response_bytes = std::num::NonZeroUsize::new(
                    model
                        .max_response_bytes
                        .unwrap_or(acteon_llm::DEFAULT_MAX_RESPONSE_BYTES),
                )
                .ok_or_else(|| {
                    format!(
                        "provider '{}': model.max_response_bytes must be greater than zero",
                        provider_cfg.name
                    )
                })?;
                let bearer_token = model
                    .bearer_token
                    .as_deref()
                    .map(|token| require_decrypt(token, master_key))
                    .transpose()?;
                let governed = acteon_llm::GovernedModelProvider::new(
                    acteon_llm::GovernedModelProviderConfig {
                        name: provider_cfg.name.clone(),
                        endpoint: endpoint.to_owned(),
                        health_endpoint: health_endpoint.to_owned(),
                        lock_file: lock_path,
                        contracts_root,
                        response_contract: response_contract.to_owned(),
                        request_contract: model.request_contract.clone(),
                        request_contract_field: model.request_contract_field.clone(),
                        model_field: model.model_field.clone(),
                        bearer_token,
                        timeout: Duration::from_secs(model.timeout_seconds.unwrap_or(30)),
                        max_response_bytes,
                        verify_identity_each_call: model.verify_identity_each_call.unwrap_or(true),
                    },
                )
                .map_err(|error| format!("provider '{}': {error}", provider_cfg.name))?;
                governed.verify_runtime_identity().await.map_err(|error| {
                    format!(
                        "provider '{}': startup model identity verification failed: {error}",
                        provider_cfg.name
                    )
                })?;
                std::sync::Arc::new(governed)
            }
            "twilio" => {
                let account_sid = provider_cfg.account_sid.as_deref().ok_or_else(|| {
                    format!(
                        "provider '{}': twilio type requires an 'account_sid' field",
                        provider_cfg.name
                    )
                })?;
                let auth_token_raw = provider_cfg.auth_token.as_deref().ok_or_else(|| {
                    format!(
                        "provider '{}': twilio type requires an 'auth_token' field",
                        provider_cfg.name
                    )
                })?;
                let auth_token = require_decrypt(auth_token_raw, master_key)?;
                let mut twilio_config = acteon_twilio::TwilioConfig::new(account_sid, auth_token);
                if let Some(ref from) = provider_cfg.from_number {
                    twilio_config = twilio_config.with_from_number(from);
                }
                std::sync::Arc::new(acteon_twilio::TwilioProvider::with_client(
                    twilio_config,
                    shared_http_client.clone(),
                ))
            }
            "teams" => {
                let webhook_url = provider_cfg
                    .webhook_url
                    .as_deref()
                    .or(provider_cfg.url.as_deref())
                    .ok_or_else(|| {
                        format!(
                            "provider '{}': teams type requires a 'webhook_url' field",
                            provider_cfg.name
                        )
                    })?;
                validate_provider_url(&provider_cfg.name, webhook_url)?;
                let teams_config = acteon_teams::TeamsConfig::new(webhook_url);
                std::sync::Arc::new(acteon_teams::TeamsProvider::with_client(
                    teams_config,
                    shared_http_client.clone(),
                ))
            }
            #[cfg(feature = "discord")]
            "discord" => {
                let webhook_url = provider_cfg
                    .webhook_url
                    .as_deref()
                    .or(provider_cfg.url.as_deref())
                    .ok_or_else(|| {
                        format!(
                            "provider '{}': discord type requires a 'webhook_url' field",
                            provider_cfg.name
                        )
                    })?;
                validate_provider_url(&provider_cfg.name, webhook_url)?;
                let mut discord_config = acteon_discord::DiscordConfig::new(webhook_url);
                if let Some(ref username) = provider_cfg.default_channel {
                    discord_config = discord_config.with_default_username(username);
                }
                std::sync::Arc::new(acteon_discord::DiscordProvider::with_client(
                    discord_config,
                    shared_http_client.clone(),
                ))
            }
            #[cfg(feature = "opsgenie")]
            "opsgenie" => {
                let og = &provider_cfg.opsgenie;
                let api_key_raw = og.api_key.as_deref().ok_or_else(|| {
                    format!(
                        "provider '{}': opsgenie type requires an 'opsgenie.api_key' field",
                        provider_cfg.name
                    )
                })?;
                let api_key = require_decrypt(api_key_raw, master_key)?;
                let mut opsgenie_config = acteon_opsgenie::OpsGenieConfig::new(api_key);
                match og.region.as_deref().map(str::to_ascii_lowercase).as_deref() {
                    Some("eu") => {
                        opsgenie_config =
                            opsgenie_config.with_region(acteon_opsgenie::OpsGenieRegion::Eu);
                    }
                    Some("us") | None => {
                        opsgenie_config =
                            opsgenie_config.with_region(acteon_opsgenie::OpsGenieRegion::Us);
                    }
                    Some(other) => {
                        return Err(format!(
                            "provider '{}': unknown opsgenie.region '{other}' (expected 'us' or 'eu')",
                            provider_cfg.name
                        )
                        .into());
                    }
                }
                if let Some(ref team) = og.default_team {
                    opsgenie_config = opsgenie_config.with_default_team(team);
                }
                if let Some(ref priority) = og.default_priority {
                    opsgenie_config = opsgenie_config.with_default_priority(priority);
                }
                if let Some(ref source) = og.default_source {
                    opsgenie_config = opsgenie_config.with_default_source(source);
                }
                if let Some(ref url) = og.api_base_url {
                    validate_provider_url(&provider_cfg.name, url)?;
                    opsgenie_config = opsgenie_config.with_api_base_url(url);
                }
                if let Some(scope_aliases) = og.scope_aliases {
                    opsgenie_config = opsgenie_config.with_scope_aliases(scope_aliases);
                }
                if let Some(max_len) = og.message_max_length {
                    opsgenie_config = opsgenie_config.with_message_max_length(max_len);
                }
                std::sync::Arc::new(acteon_opsgenie::OpsGenieProvider::with_client(
                    opsgenie_config,
                    shared_http_client.clone(),
                ))
            }
            #[cfg(feature = "victorops")]
            "victorops" => {
                let vo = &provider_cfg.victorops;
                let api_key_raw = vo.api_key.as_deref().ok_or_else(|| {
                    format!(
                        "provider '{}': victorops type requires a 'victorops.api_key' field",
                        provider_cfg.name
                    )
                })?;
                if vo.routes.is_empty() {
                    return Err(format!(
                        "provider '{}': victorops type requires at least one entry in 'victorops.routes'",
                        provider_cfg.name
                    )
                    .into());
                }
                let api_key = require_decrypt(api_key_raw, master_key)?;
                let mut victorops_config = acteon_victorops::VictorOpsConfig::new(api_key);
                for (route_name, routing_key_raw) in &vo.routes {
                    let routing_key = require_decrypt(routing_key_raw, master_key)?;
                    victorops_config = victorops_config.with_route(route_name, routing_key);
                }
                if let Some(ref default_route) = vo.default_route {
                    victorops_config = victorops_config.with_default_route(default_route);
                }
                if let Some(ref url) = vo.api_base_url {
                    validate_provider_url(&provider_cfg.name, url)?;
                    victorops_config = victorops_config.with_api_base_url(url);
                }
                if let Some(ref tool) = vo.monitoring_tool {
                    victorops_config = victorops_config.with_monitoring_tool(tool);
                }
                if let Some(scope) = vo.scope_entity_ids {
                    victorops_config = victorops_config.with_scope_entity_ids(scope);
                }
                std::sync::Arc::new(acteon_victorops::VictorOpsProvider::with_client(
                    victorops_config,
                    shared_http_client.clone(),
                ))
            }
            #[cfg(feature = "pushover")]
            "pushover" => {
                let po = &provider_cfg.pushover;
                let app_token_raw = po.app_token.as_deref().ok_or_else(|| {
                    format!(
                        "provider '{}': pushover type requires a 'pushover.app_token' field",
                        provider_cfg.name
                    )
                })?;
                if po.recipients.is_empty() {
                    return Err(format!(
                        "provider '{}': pushover type requires at least one entry in 'pushover.recipients'",
                        provider_cfg.name
                    )
                    .into());
                }
                let app_token = require_decrypt(app_token_raw, master_key)?;
                let mut pushover_config = acteon_pushover::PushoverConfig::new(app_token);
                for (name, user_key_raw) in &po.recipients {
                    let user_key = require_decrypt(user_key_raw, master_key)?;
                    pushover_config = pushover_config.with_recipient(name, user_key);
                }
                if let Some(ref default_recipient) = po.default_recipient {
                    pushover_config = pushover_config.with_default_recipient(default_recipient);
                }
                if let Some(ref url) = po.api_base_url {
                    validate_provider_url(&provider_cfg.name, url)?;
                    pushover_config = pushover_config.with_api_base_url(url);
                }
                std::sync::Arc::new(acteon_pushover::PushoverProvider::with_client(
                    pushover_config,
                    shared_http_client.clone(),
                ))
            }
            #[cfg(feature = "telegram")]
            "telegram" => {
                let tg = &provider_cfg.telegram;
                let bot_token_raw = tg.bot_token.as_deref().ok_or_else(|| {
                    format!(
                        "provider '{}': telegram type requires a 'telegram.bot_token' field",
                        provider_cfg.name
                    )
                })?;
                if tg.chats.is_empty() {
                    return Err(format!(
                        "provider '{}': telegram type requires at least one entry in 'telegram.chats'",
                        provider_cfg.name
                    )
                    .into());
                }
                let bot_token = require_decrypt(bot_token_raw, master_key)?;
                let mut telegram_config = acteon_telegram::TelegramConfig::new(bot_token);
                for (name, chat_id) in &tg.chats {
                    telegram_config = telegram_config.with_chat(name, chat_id);
                }
                if let Some(ref default_chat) = tg.default_chat {
                    telegram_config = telegram_config.with_default_chat(default_chat);
                }
                if let Some(ref parse_mode) = tg.default_parse_mode {
                    telegram_config = telegram_config.with_default_parse_mode(parse_mode);
                }
                if let Some(units) = tg.text_max_utf16_units {
                    telegram_config = telegram_config.with_text_max_utf16_units(units);
                }
                if let Some(ref url) = tg.api_base_url {
                    validate_provider_url(&provider_cfg.name, url)?;
                    telegram_config = telegram_config.with_api_base_url(url);
                }
                std::sync::Arc::new(acteon_telegram::TelegramProvider::with_client(
                    telegram_config,
                    shared_http_client.clone(),
                ))
            }
            #[cfg(feature = "wechat")]
            "wechat" => {
                let wc = &provider_cfg.wechat;
                let corp_id_raw = wc.corp_id.as_deref().ok_or_else(|| {
                    format!(
                        "provider '{}': wechat type requires a 'wechat.corp_id' field",
                        provider_cfg.name
                    )
                })?;
                let corp_secret_raw = wc.corp_secret.as_deref().ok_or_else(|| {
                    format!(
                        "provider '{}': wechat type requires a 'wechat.corp_secret' field",
                        provider_cfg.name
                    )
                })?;
                let agent_id = wc.agent_id.ok_or_else(|| {
                    format!(
                        "provider '{}': wechat type requires a numeric 'wechat.agent_id' field",
                        provider_cfg.name
                    )
                })?;
                let corp_id = require_decrypt(corp_id_raw, master_key)?;
                let corp_secret = require_decrypt(corp_secret_raw, master_key)?;
                let mut wechat_config =
                    acteon_wechat::WeChatConfig::new(corp_id, corp_secret, agent_id);
                if let Some(ref touser) = wc.default_touser {
                    wechat_config = wechat_config.with_default_touser(touser);
                }
                if let Some(ref toparty) = wc.default_toparty {
                    wechat_config = wechat_config.with_default_toparty(toparty);
                }
                if let Some(ref totag) = wc.default_totag {
                    wechat_config = wechat_config.with_default_totag(totag);
                }
                if let Some(ref msgtype) = wc.default_msgtype {
                    wechat_config = wechat_config.with_default_msgtype(msgtype);
                }
                if let Some(safe) = wc.safe {
                    wechat_config = wechat_config.with_safe(safe);
                }
                if wc.enable_duplicate_check == Some(true) {
                    let interval = wc.duplicate_check_interval.ok_or_else(|| {
                        format!(
                            "provider '{}': wechat.enable_duplicate_check=true requires 'wechat.duplicate_check_interval'",
                            provider_cfg.name
                        )
                    })?;
                    if interval > acteon_wechat::MAX_DUPLICATE_CHECK_INTERVAL_SECONDS {
                        return Err(format!(
                            "provider '{}': wechat.duplicate_check_interval={interval} exceeds the WeChat API maximum of {} seconds",
                            provider_cfg.name,
                            acteon_wechat::MAX_DUPLICATE_CHECK_INTERVAL_SECONDS
                        )
                        .into());
                    }
                    wechat_config = wechat_config.with_duplicate_check(interval);
                }
                if let Some(buffer) = wc.token_refresh_buffer_seconds {
                    wechat_config = wechat_config.with_token_refresh_buffer_seconds(buffer);
                }
                if let Some(ref url) = wc.api_base_url {
                    validate_provider_url(&provider_cfg.name, url)?;
                    wechat_config = wechat_config.with_api_base_url(url);
                }
                std::sync::Arc::new(acteon_wechat::WeChatProvider::with_client(
                    wechat_config,
                    shared_http_client.clone(),
                ))
            }
            "email" => {
                let from_address = provider_cfg.from_address.as_deref().ok_or_else(|| {
                    format!(
                        "provider '{}': email type requires a 'from_address' field",
                        provider_cfg.name
                    )
                })?;
                let backend = provider_cfg.email_backend.as_deref().unwrap_or("smtp");
                match backend {
                    "smtp" => {
                        let smtp_host = provider_cfg.smtp_host.as_deref().ok_or_else(|| {
                            format!(
                                "provider '{}': email/smtp backend requires a 'smtp_host' field",
                                provider_cfg.name
                            )
                        })?;
                        let mut email_config =
                            acteon_email::EmailConfig::new(smtp_host, from_address);
                        if let Some(port) = provider_cfg.smtp_port {
                            email_config = email_config.with_port(port);
                        }
                        if let Some(tls) = provider_cfg.tls {
                            email_config = email_config.with_tls(tls);
                        }
                        if let (Some(user), Some(pass_raw)) =
                            (&provider_cfg.username, &provider_cfg.password)
                        {
                            let pass = require_decrypt(pass_raw, master_key)?;
                            email_config = email_config.with_credentials(user, pass);
                        }
                        std::sync::Arc::new(
                            acteon_email::EmailProvider::new(&email_config)
                                .map_err(|e| format!("provider '{}': {e}", provider_cfg.name))?,
                        )
                    }
                    #[cfg(feature = "aws-ses")]
                    "ses" => {
                        let region = provider_cfg.aws_region.as_deref().unwrap_or("us-east-1");
                        let mut email_config = acteon_email::EmailConfig::ses(region, from_address);
                        if let Some(ref url) = provider_cfg.aws_endpoint_url {
                            email_config = email_config.with_aws_endpoint_url(url);
                        }
                        if let Some(ref arn) = provider_cfg.aws_role_arn {
                            email_config = email_config.with_aws_role_arn(arn);
                        }
                        if let Some(ref set) = provider_cfg.ses_configuration_set {
                            email_config = email_config.with_ses_configuration_set(set);
                        }
                        if let Some(ref name) = provider_cfg.aws_session_name {
                            email_config = email_config.with_aws_session_name(name);
                        }
                        if let Some(ref ext_id) = provider_cfg.aws_external_id {
                            email_config = email_config.with_aws_external_id(ext_id);
                        }
                        std::sync::Arc::new(acteon_email::EmailProvider::ses(&email_config).await)
                    }
                    #[cfg(not(feature = "aws-ses"))]
                    "ses" => {
                        return Err(format!(
                            "provider '{}': email backend 'ses' requires building acteon-server with --features aws-ses",
                            provider_cfg.name
                        )
                        .into());
                    }
                    other => {
                        return Err(format!(
                            "provider '{}': unknown email backend '{other}' (expected 'smtp' or 'ses')",
                            provider_cfg.name
                        )
                        .into());
                    }
                }
            }
            #[cfg(feature = "aws-sns")]
            "aws-sns" => {
                let region = provider_cfg.aws_region.as_deref().unwrap_or("us-east-1");
                let mut sns_config = acteon_aws::SnsConfig::new(region);
                if let Some(ref arn) = provider_cfg.topic_arn {
                    sns_config = sns_config.with_topic_arn(arn);
                }
                if let Some(ref url) = provider_cfg.aws_endpoint_url {
                    sns_config = sns_config.with_endpoint_url(url);
                }
                if let Some(ref arn) = provider_cfg.aws_role_arn {
                    sns_config = sns_config.with_role_arn(arn);
                }
                if let Some(ref name) = provider_cfg.aws_session_name {
                    sns_config = sns_config.with_session_name(name);
                }
                if let Some(ref ext_id) = provider_cfg.aws_external_id {
                    sns_config = sns_config.with_external_id(ext_id);
                }
                std::sync::Arc::new(acteon_aws::SnsProvider::new(sns_config).await)
            }
            #[cfg(feature = "aws-lambda")]
            "aws-lambda" => {
                let region = provider_cfg.aws_region.as_deref().unwrap_or("us-east-1");
                let mut lambda_config = acteon_aws::LambdaConfig::new(region);
                if let Some(ref name) = provider_cfg.function_name {
                    lambda_config = lambda_config.with_function_name(name);
                }
                if let Some(ref q) = provider_cfg.qualifier {
                    lambda_config = lambda_config.with_qualifier(q);
                }
                if let Some(ref url) = provider_cfg.aws_endpoint_url {
                    lambda_config = lambda_config.with_endpoint_url(url);
                }
                if let Some(ref arn) = provider_cfg.aws_role_arn {
                    lambda_config = lambda_config.with_role_arn(arn);
                }
                if let Some(ref name) = provider_cfg.aws_session_name {
                    lambda_config = lambda_config.with_session_name(name);
                }
                if let Some(ref ext_id) = provider_cfg.aws_external_id {
                    lambda_config = lambda_config.with_external_id(ext_id);
                }
                std::sync::Arc::new(acteon_aws::LambdaProvider::new(lambda_config).await)
            }
            #[cfg(feature = "aws-eventbridge")]
            "aws-eventbridge" => {
                let region = provider_cfg.aws_region.as_deref().unwrap_or("us-east-1");
                let mut eb_config = acteon_aws::EventBridgeConfig::new(region);
                if let Some(ref bus) = provider_cfg.event_bus_name {
                    eb_config = eb_config.with_event_bus_name(bus);
                }
                if let Some(ref url) = provider_cfg.aws_endpoint_url {
                    eb_config = eb_config.with_endpoint_url(url);
                }
                if let Some(ref arn) = provider_cfg.aws_role_arn {
                    eb_config = eb_config.with_role_arn(arn);
                }
                if let Some(ref name) = provider_cfg.aws_session_name {
                    eb_config = eb_config.with_session_name(name);
                }
                if let Some(ref ext_id) = provider_cfg.aws_external_id {
                    eb_config = eb_config.with_external_id(ext_id);
                }
                std::sync::Arc::new(acteon_aws::EventBridgeProvider::new(eb_config).await)
            }
            #[cfg(feature = "aws-sqs")]
            "aws-sqs" => {
                let region = provider_cfg.aws_region.as_deref().unwrap_or("us-east-1");
                let mut sqs_config = acteon_aws::SqsConfig::new(region);
                if let Some(ref url) = provider_cfg.queue_url {
                    sqs_config = sqs_config.with_queue_url(url);
                }
                if let Some(ref url) = provider_cfg.aws_endpoint_url {
                    sqs_config = sqs_config.with_endpoint_url(url);
                }
                if let Some(ref arn) = provider_cfg.aws_role_arn {
                    sqs_config = sqs_config.with_role_arn(arn);
                }
                if let Some(ref name) = provider_cfg.aws_session_name {
                    sqs_config = sqs_config.with_session_name(name);
                }
                if let Some(ref ext_id) = provider_cfg.aws_external_id {
                    sqs_config = sqs_config.with_external_id(ext_id);
                }
                std::sync::Arc::new(acteon_aws::SqsProvider::new(sqs_config).await)
            }
            #[cfg(feature = "aws-s3")]
            "aws-s3" => {
                let region = provider_cfg.aws_region.as_deref().unwrap_or("us-east-1");
                let mut s3_config = acteon_aws::S3Config::new(region);
                if let Some(ref bucket) = provider_cfg.bucket_name {
                    s3_config = s3_config.with_bucket(bucket);
                }
                if let Some(ref prefix) = provider_cfg.object_prefix {
                    s3_config = s3_config.with_prefix(prefix);
                }
                if let Some(ref url) = provider_cfg.aws_endpoint_url {
                    s3_config = s3_config.with_endpoint_url(url);
                }
                if let Some(ref arn) = provider_cfg.aws_role_arn {
                    s3_config = s3_config.with_role_arn(arn);
                }
                if let Some(ref name) = provider_cfg.aws_session_name {
                    s3_config = s3_config.with_session_name(name);
                }
                if let Some(ref ext_id) = provider_cfg.aws_external_id {
                    s3_config = s3_config.with_external_id(ext_id);
                }
                std::sync::Arc::new(acteon_aws::S3Provider::new(s3_config).await)
            }
            #[cfg(feature = "aws-ec2")]
            "aws-ec2" => {
                let region = provider_cfg.aws_region.as_deref().unwrap_or("us-east-1");
                let mut ec2_config = acteon_aws::Ec2Config::new(region);
                if let Some(ref ids) = provider_cfg.default_security_group_ids {
                    ec2_config = ec2_config.with_default_security_group_ids(ids.clone());
                }
                if let Some(ref sid) = provider_cfg.default_subnet_id {
                    ec2_config = ec2_config.with_default_subnet_id(sid);
                }
                if let Some(ref kn) = provider_cfg.default_key_name {
                    ec2_config = ec2_config.with_default_key_name(kn);
                }
                if let Some(ref url) = provider_cfg.aws_endpoint_url {
                    ec2_config = ec2_config.with_endpoint_url(url);
                }
                if let Some(ref arn) = provider_cfg.aws_role_arn {
                    ec2_config = ec2_config.with_role_arn(arn);
                }
                if let Some(ref name) = provider_cfg.aws_session_name {
                    ec2_config = ec2_config.with_session_name(name);
                }
                if let Some(ref ext_id) = provider_cfg.aws_external_id {
                    ec2_config = ec2_config.with_external_id(ext_id);
                }
                let ec2 = std::sync::Arc::new(acteon_aws::Ec2Provider::new(ec2_config).await);
                builder = builder.resource_lookup(
                    provider_cfg.name.clone(),
                    std::sync::Arc::clone(&ec2)
                        as std::sync::Arc<dyn acteon_provider::ResourceLookup>,
                );
                ec2
            }
            #[cfg(feature = "aws-autoscaling")]
            "aws-autoscaling" => {
                let region = provider_cfg.aws_region.as_deref().unwrap_or("us-east-1");
                let mut asg_config = acteon_aws::AutoScalingConfig::new(region);
                if let Some(ref url) = provider_cfg.aws_endpoint_url {
                    asg_config = asg_config.with_endpoint_url(url);
                }
                if let Some(ref arn) = provider_cfg.aws_role_arn {
                    asg_config = asg_config.with_role_arn(arn);
                }
                if let Some(ref name) = provider_cfg.aws_session_name {
                    asg_config = asg_config.with_session_name(name);
                }
                if let Some(ref ext_id) = provider_cfg.aws_external_id {
                    asg_config = asg_config.with_external_id(ext_id);
                }
                let asg =
                    std::sync::Arc::new(acteon_aws::AutoScalingProvider::new(asg_config).await);
                builder = builder.resource_lookup(
                    provider_cfg.name.clone(),
                    std::sync::Arc::clone(&asg)
                        as std::sync::Arc<dyn acteon_provider::ResourceLookup>,
                );
                asg
            }
            #[cfg(feature = "azure-blob")]
            "azure-blob" => {
                let location = provider_cfg.azure_location.as_deref().unwrap_or("eastus");
                let mut blob_config = acteon_azure::BlobConfig::new(location);
                if let Some(ref name) = provider_cfg.azure_account_name {
                    blob_config = blob_config.with_account_name(name);
                }
                if let Some(ref container) = provider_cfg.azure_container_name {
                    blob_config = blob_config.with_container_name(container);
                }
                if let Some(ref prefix) = provider_cfg.azure_blob_prefix {
                    blob_config = blob_config.with_prefix(prefix);
                }
                if let Some(ref url) = provider_cfg.azure_endpoint_url {
                    blob_config = blob_config.with_endpoint_url(url);
                }
                if let Some(ref tid) = provider_cfg.azure_tenant_id {
                    blob_config = blob_config.with_tenant_id(tid);
                }
                if let Some(ref cid) = provider_cfg.azure_client_id {
                    blob_config = blob_config.with_client_id(cid);
                }
                if let Some(ref cred) = provider_cfg.azure_client_credential {
                    let decrypted = require_decrypt(cred, master_key)?;
                    blob_config = blob_config.with_client_credential(decrypted);
                }
                std::sync::Arc::new(
                    acteon_azure::BlobProvider::new(blob_config)
                        .await
                        .map_err(|e| format!("provider '{}': {e}", provider_cfg.name))?,
                )
            }
            #[cfg(feature = "azure-eventhubs")]
            "azure-eventhubs" => {
                let location = provider_cfg.azure_location.as_deref().unwrap_or("eastus");
                let mut eh_config = acteon_azure::EventHubsConfig::new(location);
                if let Some(ref ns) = provider_cfg.azure_namespace {
                    eh_config = eh_config.with_namespace(ns);
                }
                if let Some(ref name) = provider_cfg.azure_event_hub_name {
                    eh_config = eh_config.with_event_hub_name(name);
                }
                if let Some(ref url) = provider_cfg.azure_endpoint_url {
                    eh_config = eh_config.with_endpoint_url(url);
                }
                if let Some(ref tid) = provider_cfg.azure_tenant_id {
                    eh_config = eh_config.with_tenant_id(tid);
                }
                if let Some(ref cid) = provider_cfg.azure_client_id {
                    eh_config = eh_config.with_client_id(cid);
                }
                if let Some(ref cred) = provider_cfg.azure_client_credential {
                    let decrypted = require_decrypt(cred, master_key)?;
                    eh_config = eh_config.with_client_credential(decrypted);
                }
                std::sync::Arc::new(
                    acteon_azure::EventHubsProvider::new(eh_config)
                        .await
                        .map_err(|e| format!("provider '{}': {e}", provider_cfg.name))?,
                )
            }
            #[cfg(feature = "gcp-pubsub")]
            "gcp-pubsub" => {
                let project_id = provider_cfg.gcp_project_id.as_deref().ok_or_else(|| {
                    format!(
                        "provider '{}': gcp_project_id is required for gcp-pubsub",
                        provider_cfg.name
                    )
                })?;
                let mut ps_config = acteon_gcp::PubSubConfig::new(project_id);
                if let Some(ref topic) = provider_cfg.gcp_topic {
                    ps_config = ps_config.with_topic(topic);
                }
                if let Some(ref url) = provider_cfg.gcp_endpoint_url {
                    ps_config = ps_config.with_endpoint_url(url);
                }
                if let Some(ref path) = provider_cfg.gcp_credentials_path {
                    let decrypted = require_decrypt(path, master_key)?;
                    ps_config = ps_config.with_credentials_path(decrypted);
                }
                if let Some(ref json) = provider_cfg.gcp_credentials_json {
                    let decrypted = require_decrypt(json, master_key)?;
                    ps_config = ps_config.with_credentials_json(decrypted);
                }
                std::sync::Arc::new(
                    acteon_gcp::PubSubProvider::new(ps_config)
                        .await
                        .map_err(|e| format!("provider '{}': {e}", provider_cfg.name))?,
                )
            }
            #[cfg(feature = "gcp-storage")]
            "gcp-storage" => {
                let project_id = provider_cfg.gcp_project_id.as_deref().ok_or_else(|| {
                    format!(
                        "provider '{}': gcp_project_id is required for gcp-storage",
                        provider_cfg.name
                    )
                })?;
                let mut storage_config = acteon_gcp::StorageConfig::new(project_id);
                if let Some(ref bucket) = provider_cfg.gcp_bucket {
                    storage_config = storage_config.with_bucket(bucket);
                }
                if let Some(ref prefix) = provider_cfg.gcp_object_prefix {
                    storage_config = storage_config.with_prefix(prefix);
                }
                if let Some(ref url) = provider_cfg.gcp_endpoint_url {
                    storage_config = storage_config.with_endpoint_url(url);
                }
                if let Some(ref path) = provider_cfg.gcp_credentials_path {
                    let decrypted = require_decrypt(path, master_key)?;
                    storage_config = storage_config.with_credentials_path(decrypted);
                }
                if let Some(ref json) = provider_cfg.gcp_credentials_json {
                    let decrypted = require_decrypt(json, master_key)?;
                    storage_config = storage_config.with_credentials_json(decrypted);
                }
                std::sync::Arc::new(
                    acteon_gcp::StorageProvider::new(storage_config)
                        .await
                        .map_err(|e| format!("provider '{}': {e}", provider_cfg.name))?,
                )
            }
            #[cfg(feature = "swarm")]
            "swarm" => {
                let sw = &provider_cfg.swarm;
                let config_path = sw.config_path.as_deref().ok_or_else(|| {
                    format!(
                        "provider '{}': swarm type requires a 'swarm.config_path' field",
                        provider_cfg.name
                    )
                })?;
                let hooks_binary = sw.hooks_binary.as_deref().ok_or_else(|| {
                    format!(
                        "provider '{}': swarm type requires a 'swarm.hooks_binary' field",
                        provider_cfg.name
                    )
                })?;
                let swarm_config =
                    acteon_swarm::SwarmConfig::from_file(std::path::Path::new(config_path))
                        .map_err(|e| {
                            format!(
                                "provider '{}': failed to load swarm config: {e}",
                                provider_cfg.name
                            )
                        })?;
                let roles = acteon_swarm::RoleRegistry::with_config(
                    swarm_config.defaults.engine,
                    &swarm_config.roles,
                );
                let registry = if let Some(r) = swarm_registry_state.clone() {
                    r
                } else {
                    let executor =
                        std::sync::Arc::new(acteon_swarm_provider::DefaultSwarmExecutor::new(
                            swarm_config.clone(),
                            roles,
                            std::path::PathBuf::from(hooks_binary),
                        ));
                    let sink = std::sync::Arc::new(acteon_swarm_provider::LoggingSink);
                    let reg = acteon_swarm_provider::SwarmRunRegistry::new(
                        executor,
                        sink,
                        sw.max_concurrent_runs.unwrap_or(4),
                    );
                    *swarm_registry_state = Some(reg.clone());
                    reg
                };
                std::sync::Arc::new(acteon_swarm_provider::SwarmProvider::new(
                    &provider_cfg.name,
                    registry,
                ))
            }
            other => {
                // Check if the user requested a provider that's not compiled in.
                let feature_hint = match other {
                    "aws-sns" | "aws-lambda" | "aws-eventbridge" | "aws-sqs" | "aws-s3"
                    | "aws-ec2" | "aws-autoscaling" | "azure-blob" | "azure-eventhubs"
                    | "gcp-pubsub" | "gcp-storage" | "opsgenie" | "victorops" | "pushover"
                    | "telegram" | "wechat" | "discord" | "swarm" => {
                        format!(
                            ". Hint: enable the '{other}' feature on acteon-server \
                             (cargo build --features {other})"
                        )
                    }
                    _ => String::new(),
                };
                return Err(format!(
                    "provider '{}': unknown type '{other}'{feature_hint}",
                    provider_cfg.name
                )
                .into());
            }
        };
        execution_providers.register(Arc::clone(&provider), qualified_webhook)?;
        builder = builder.provider(provider);
    }
    if !config.providers.is_empty() {
        info!(
            count = config.providers.len(),
            "providers registered from config"
        );
    }

    Ok(builder)
}

/// Check operator-controlled integration URLs with the shared public policy.
fn validate_provider_url(provider_name: &str, url: &str) -> Result<(), String> {
    acteon_http::OutboundPolicy::default()
        .validate_url(url)
        .map(|_| ())
        .map_err(|error| format!("provider '{provider_name}': {error}"))
}

fn required_model_field<'a>(
    provider_name: &str,
    field: &str,
    value: Option<&'a str>,
) -> Result<&'a str, String> {
    value
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| {
            format!("provider '{provider_name}': governed-model type requires '{field}'")
        })
}
