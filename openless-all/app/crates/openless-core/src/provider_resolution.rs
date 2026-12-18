use std::sync::Arc;

use crate::credentials::{
    first_enabled_channel, ChannelKind, CredentialKey, CredentialNamespace, CredentialStore,
    ProviderChannelId, ProviderSlot, ProviderType, OMNI_MODEL_ACCOUNT,
};
use crate::dictation_context::ProviderInvocation;
use crate::errors::{BackendError, BackendErrorCode};
use crate::shared_types::{effective_pipeline_mode, PipelineMode, UserPreferences};

async fn build_invocation_for_channel(
    credential_store: &Arc<dyn CredentialStore>,
    slot: ProviderSlot,
    provider_id: String,
    provider_type: String,
) -> Result<ProviderInvocation, BackendError> {
    channel_invocation(credential_store, slot, provider_id, provider_type).await
}

pub(crate) async fn channel_invocation(
    credential_store: &Arc<dyn CredentialStore>,
    slot: ProviderSlot,
    provider_id: String,
    provider_type: String,
) -> Result<ProviderInvocation, BackendError> {
    let provider_id = ProviderChannelId::new(provider_id)?;
    let provider_type = ProviderType::new(provider_type)?;
    let (namespace, channel_id, account) = match slot {
        ProviderSlot::Asr => (
            CredentialNamespace::Asr,
            Some(provider_id.as_str().to_string()),
            "asr.model",
        ),
        ProviderSlot::Llm => (
            CredentialNamespace::Llm,
            Some(provider_id.as_str().to_string()),
            "ark.model_id",
        ),
        ProviderSlot::Omni => (CredentialNamespace::Omni, None, "omni.model"),
    };
    let model = if slot == ProviderSlot::Omni {
        let scoped_key = CredentialKey::new(
            CredentialNamespace::Omni,
            Some(provider_id.as_str().to_string()),
            "omni.model",
        )?;
        let scoped = match credential_store.read(scoped_key).await {
            Ok(value) => value
                .map(crate::credentials::SecretValue::into_exposed)
                .filter(|value| !value.trim().is_empty()),
            Err(error) if error.code == BackendErrorCode::Unsupported => None,
            Err(error) => return Err(error),
        };
        if scoped.is_some() {
            scoped
        } else {
            let legacy_key = CredentialKey::new(CredentialNamespace::Omni, None, "omni.model")?;
            match credential_store.read(legacy_key).await {
                Ok(value) => value
                    .map(crate::credentials::SecretValue::into_exposed)
                    .filter(|value| !value.trim().is_empty()),
                Err(error) if error.code == BackendErrorCode::Unsupported => None,
                Err(error) => return Err(error),
            }
        }
    } else {
        let model_key = CredentialKey::new(namespace, channel_id, account)?;
        match credential_store.read(model_key).await {
            Ok(value) => value
                .map(crate::credentials::SecretValue::into_exposed)
                .filter(|value| !value.trim().is_empty()),
            Err(error) if error.code == BackendErrorCode::Unsupported => None,
            Err(error) => return Err(error),
        }
    };
    Ok(ProviderInvocation {
        provider_id: provider_id.into_inner(),
        provider_type: provider_type.into_inner(),
        model,
        language: None,
        prompt: None,
        runtime: None,
        keep_loaded_secs: None,
    })
}

pub(crate) async fn resolve_session_provider(
    credential_store: &Arc<dyn CredentialStore>,
    slot: ProviderSlot,
    preference_fallback: &str,
) -> Result<ProviderInvocation, BackendError> {
    let (primary, _) =
        resolve_session_providers(credential_store, slot, preference_fallback).await?;
    Ok(primary)
}

/// Resolve the primary enabled provider plus all remaining enabled providers in
/// user-defined channel priority order for seamless ordered failover.
pub(crate) async fn resolve_session_providers(
    credential_store: &Arc<dyn CredentialStore>,
    slot: ProviderSlot,
    preference_fallback: &str,
) -> Result<(ProviderInvocation, Vec<ProviderInvocation>), BackendError> {
    let channel_kind = match slot {
        ProviderSlot::Asr => Some(ChannelKind::Asr),
        ProviderSlot::Llm => Some(ChannelKind::Llm),
        ProviderSlot::Omni => None,
    };
    let enabled_channels = if let Some(kind) = channel_kind {
        match credential_store.list_channels(kind).await {
            Ok(channels) if !channels.is_empty() => {
                // Confirm at least one channel is enabled using the canonical helper.
                if first_enabled_channel(&channels).is_none() {
                    return Err(BackendError::new(
                        BackendErrorCode::InvalidState,
                        "no provider channel is enabled",
                    ));
                }
                let mut sorted = channels;
                sorted.sort_by_key(|channel| channel.order);
                sorted
                    .into_iter()
                    .filter(|channel| channel.enabled)
                    .collect::<Vec<_>>()
            }
            Ok(_) => Vec::new(),
            Err(error) if error.code == BackendErrorCode::Unsupported => Vec::new(),
            Err(error) => return Err(error),
        }
    } else {
        Vec::new()
    };

    if !enabled_channels.is_empty() {
        let mut invocations = Vec::with_capacity(enabled_channels.len());
        for channel in enabled_channels {
            invocations.push(
                build_invocation_for_channel(
                    credential_store,
                    slot,
                    channel.id,
                    channel.provider_type,
                )
                .await?,
            );
        }
        let primary = invocations.remove(0);
        return Ok((primary, invocations));
    }

    let legacy_id = match credential_store.active_provider(slot).await {
        Ok(provider) if !provider.trim().is_empty() => provider,
        Ok(_) => preference_fallback.to_string(),
        Err(error) if error.code == BackendErrorCode::Unsupported => {
            preference_fallback.to_string()
        }
        Err(error) => return Err(error),
    };
    let primary =
        build_invocation_for_channel(credential_store, slot, legacy_id.clone(), legacy_id).await?;
    Ok((primary, Vec::new()))
}

/// Resolve an explicit ASR channel id (enabled or disabled) or the `"omni"`
/// multimodal bridge for manual history retranscription.
pub(crate) async fn resolve_specific_asr_channel(
    credential_store: &Arc<dyn CredentialStore>,
    channel_id: &str,
) -> Result<ProviderInvocation, BackendError> {
    let trimmed = channel_id.trim();
    if trimmed.is_empty() {
        return Err(BackendError::new(
            BackendErrorCode::InvalidArgument,
            "ASR channel id must not be empty",
        ));
    }
    match credential_store.list_channels(ChannelKind::Asr).await {
        Ok(channels) if !channels.is_empty() => {
            if let Some(channel) = channels.into_iter().find(|c| c.id == trimmed) {
                return build_invocation_for_channel(
                    credential_store,
                    ProviderSlot::Asr,
                    channel.id,
                    channel.provider_type,
                )
                .await;
            }
            if trimmed == crate::provider_rules::OMNI_ASR_PROVIDER_ID {
                return Ok(ProviderInvocation::new(
                    crate::provider_rules::OMNI_ASR_PROVIDER_ID,
                    crate::provider_rules::OMNI_ASR_PROVIDER_ID,
                ));
            }
            Err(BackendError::new(
                BackendErrorCode::InvalidArgument,
                format!("unknown ASR channel: {trimmed}"),
            ))
        }
        Ok(_) => {
            if trimmed == crate::provider_rules::OMNI_ASR_PROVIDER_ID {
                return Ok(ProviderInvocation::new(
                    crate::provider_rules::OMNI_ASR_PROVIDER_ID,
                    crate::provider_rules::OMNI_ASR_PROVIDER_ID,
                ));
            }
            build_invocation_for_channel(
                credential_store,
                ProviderSlot::Asr,
                trimmed.to_string(),
                trimmed.to_string(),
            )
            .await
        }
        Err(error) if error.code == BackendErrorCode::Unsupported => {
            if trimmed == crate::provider_rules::OMNI_ASR_PROVIDER_ID {
                return Ok(ProviderInvocation::new(
                    crate::provider_rules::OMNI_ASR_PROVIDER_ID,
                    crate::provider_rules::OMNI_ASR_PROVIDER_ID,
                ));
            }
            build_invocation_for_channel(
                credential_store,
                ProviderSlot::Asr,
                trimmed.to_string(),
                trimmed.to_string(),
            )
            .await
        }
        Err(error) => Err(error),
    }
}

/// Text dependency for selection polish and selection voice.
///
/// Multimodal mode uses the Omni channel. Traditional mode uses the LLM slot.
/// The two configurations stay independent: a missing LLM must not block Omni.
pub(crate) async fn resolve_selection_text_provider(
    credential_store: &Arc<dyn CredentialStore>,
    preferences: &UserPreferences,
) -> Result<ProviderInvocation, BackendError> {
    let mode = effective_pipeline_mode(
        preferences.multimodal_pipeline_enabled,
        preferences.pipeline_mode,
    );
    match mode {
        PipelineMode::Deepseek => Ok(crate::deepseek_suite::invocation(false)),
        PipelineMode::Multimodal => {
            resolve_active_omni_provider_invocation(
                credential_store,
                &preferences.active_omni_provider,
            )
            .await
        }
        PipelineMode::Traditional => {
            resolve_session_provider(
                credential_store,
                ProviderSlot::Llm,
                &preferences.active_llm_provider,
            )
            .await
        }
    }
}

pub(crate) async fn resolve_active_omni_provider_invocation(
    credential_store: &Arc<dyn CredentialStore>,
    preference_fallback: &str,
) -> Result<ProviderInvocation, BackendError> {
    let mut invocation = resolve_session_provider(
        credential_store,
        ProviderSlot::Omni,
        preference_fallback,
    )
    .await?;
    if invocation
        .model
        .as_deref()
        .is_none_or(|model| model.trim().is_empty())
    {
        invocation.model = read_scoped_omni_model(credential_store, &invocation.provider_id).await?;
    }
    Ok(invocation)
}

pub(crate) async fn resolve_omni_provider_invocation(
    credential_store: &Arc<dyn CredentialStore>,
    provider_id: &str,
) -> Result<ProviderInvocation, BackendError> {
    let channel_id = ProviderChannelId::new(provider_id)?;
    let provider_type = ProviderType::new(provider_id)?;
    // An unscoped read targets the active channel. Leave the recorded channel's
    // model unset so the provider builder can apply its own default.
    let model = read_scoped_omni_model(credential_store, channel_id.as_str()).await?;
    Ok(ProviderInvocation {
        provider_id: channel_id.into_inner(),
        provider_type: provider_type.into_inner(),
        model,
        language: None,
        prompt: None,
        runtime: None,
        keep_loaded_secs: None,
    })
}

async fn read_scoped_omni_model(
    credential_store: &Arc<dyn CredentialStore>,
    provider_id: &str,
) -> Result<Option<String>, BackendError> {
    let key = CredentialKey::new(
        CredentialNamespace::Omni,
        Some(provider_id.to_string()),
        OMNI_MODEL_ACCOUNT,
    )?;
    match credential_store.read(key).await {
        Ok(value) => Ok(value
            .map(crate::credentials::SecretValue::into_exposed)
            .filter(|model| !model.trim().is_empty())),
        Err(error) if error.code == BackendErrorCode::Unsupported => Ok(None),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::credentials::{
        ChannelMutation, ChannelMutationResult, ChannelSummary, CredentialDirectory,
        CredentialMetadata, CredentialMetadataStore, InMemoryCredentialStore, SecretValue,
    };

    async fn restored_store(enabled: bool, stale: &str) -> Arc<InMemoryCredentialStore> {
        let store = Arc::new(InMemoryCredentialStore::default());
        store
            .save_metadata(CredentialMetadata::from_parts(
                vec![
                    ChannelSummary {
                        id: "old-local".into(),
                        name: String::new(),
                        provider_type: "local-qwen3-mlx".into(),
                        enabled: false,
                        order: 2,
                        last_test: None,
                    },
                    ChannelSummary {
                        id: "cloud-account".into(),
                        name: String::new(),
                        provider_type: "tencent-cloud".into(),
                        enabled,
                        order: 0,
                        last_test: None,
                    },
                ],
                vec![],
                stale,
                "",
                "",
                0,
            ))
            .await
            .unwrap();
        store
            .write(
                CredentialKey::new(
                    CredentialNamespace::Asr,
                    Some("cloud-account".into()),
                    "asr.model",
                )
                .unwrap(),
                SecretValue::new("Hy-ASR-3.0-preview"),
            )
            .await
            .unwrap();
        store
    }

    #[tokio::test]
    async fn restored_channel_selection_resolves_actual_cloud_id_protocol_and_model() {
        for stale in ["local-qwen3-mlx", "old-local", "missing", ""] {
            let credential_store: Arc<dyn CredentialStore> = restored_store(true, stale).await;
            let resolved =
                resolve_session_provider(&credential_store, ProviderSlot::Asr, "local-qwen3-mlx")
                    .await
                    .unwrap();
            assert_eq!(resolved.provider_id, "cloud-account");
            assert_eq!(resolved.provider_type, "tencent-cloud");
            assert_eq!(resolved.model.as_deref(), Some("Hy-ASR-3.0-preview"));
        }
    }

    #[tokio::test]
    async fn all_disabled_channels_block_legacy_preference_fallback() {
        let credential_store: Arc<dyn CredentialStore> =
            restored_store(false, "local-qwen3-mlx").await;
        let error =
            resolve_session_provider(&credential_store, ProviderSlot::Asr, "local-qwen3-mlx")
                .await
                .unwrap_err();
        assert_eq!(error.code, BackendErrorCode::InvalidState);
    }

    #[tokio::test]
    async fn reordered_asr_channel_wins_over_stale_preference() {
        let store = Arc::new(InMemoryCredentialStore::default());
        let directory = CredentialDirectory::new(store.clone());
        for provider_type in ["foundry-local-whisper", "volcengine", "volcengine"] {
            directory
                .mutate_channel(ChannelMutation::Create {
                    kind: ChannelKind::Asr,
                    provider_type: provider_type.into(),
                    name: provider_type.into(),
                })
                .await
                .unwrap();
        }
        directory
            .mutate_channel(ChannelMutation::Reorder {
                kind: ChannelKind::Asr,
                ids: vec![
                    "volcengine-2".into(),
                    "volcengine".into(),
                    "foundry-local-whisper".into(),
                ],
            })
            .await
            .unwrap();
        assert_eq!(
            directory.active_provider(ProviderSlot::Asr).await.unwrap(),
            "volcengine-2"
        );

        let credential_store: Arc<dyn CredentialStore> = store;
        for stale_preference in ["foundry-local-whisper", "volcengine"] {
            let resolved =
                resolve_session_provider(&credential_store, ProviderSlot::Asr, stale_preference)
                    .await
                    .unwrap();
            assert_eq!(resolved.provider_id, "volcengine-2");
            assert_eq!(resolved.provider_type, "volcengine");
        }
    }

    #[tokio::test]
    async fn empty_asr_selection_uses_legacy_preference_fallback() {
        let credential_store: Arc<dyn CredentialStore> =
            Arc::new(InMemoryCredentialStore::default());
        let resolved = resolve_session_provider(&credential_store, ProviderSlot::Asr, "volcengine")
            .await
            .unwrap();
        assert_eq!(resolved.provider_id, "volcengine");
        assert_eq!(resolved.provider_type, "volcengine");
    }

    #[tokio::test]
    async fn selection_text_provider_follows_the_active_pipeline() {
        use crate::shared_types::UserPreferences;

        let store = Arc::new(InMemoryCredentialStore::default());
        let directory = CredentialDirectory::new(store.clone());
        let created = directory
            .mutate_channel(ChannelMutation::Create {
                kind: ChannelKind::Llm,
                provider_type: "openai-compatible".into(),
                name: "Selection LLM".into(),
            })
            .await
            .unwrap();
        let ChannelMutationResult::Created(llm_id) = created else {
            panic!("LLM channel should be created");
        };
        store
            .write(
                CredentialKey::new(
                    CredentialNamespace::Llm,
                    Some(llm_id.clone()),
                    crate::credentials::LLM_MODEL_ACCOUNT,
                )
                .unwrap(),
                SecretValue::new("llm-model"),
            )
            .await
            .unwrap();
        directory
            .set_active_provider(ProviderSlot::Omni, "dashscope-omni".into())
            .await
            .unwrap();
        store
            .write(
                CredentialKey::new(
                    CredentialNamespace::Omni,
                    Some("dashscope-omni".into()),
                    crate::credentials::OMNI_API_KEY_ACCOUNT,
                )
                .unwrap(),
                SecretValue::new("omni-key"),
            )
            .await
            .unwrap();
        store
            .write(
                CredentialKey::new(
                    CredentialNamespace::Omni,
                    Some("dashscope-omni".into()),
                    crate::credentials::OMNI_MODEL_ACCOUNT,
                )
                .unwrap(),
                SecretValue::new("omni-model"),
            )
            .await
            .unwrap();

        let credential_store: Arc<dyn CredentialStore> = store.clone();
        let mut preferences = UserPreferences {
            multimodal_pipeline_enabled: true,
            pipeline_mode: crate::shared_types::PipelineMode::Traditional,
            active_llm_provider: "stale-llm".into(),
            active_omni_provider: "stale-omni".into(),
            ..Default::default()
        };

        let traditional = resolve_selection_text_provider(&credential_store, &preferences)
            .await
            .unwrap();
        assert_eq!(traditional.provider_id, llm_id);
        assert_eq!(traditional.provider_type, "openai-compatible");
        assert_eq!(traditional.model.as_deref(), Some("llm-model"));

        preferences.multimodal_pipeline_enabled = false;
        preferences.pipeline_mode = crate::shared_types::PipelineMode::Multimodal;
        let gated = resolve_selection_text_provider(&credential_store, &preferences)
            .await
            .unwrap();
        assert_eq!(gated.provider_id, llm_id);
        assert_eq!(gated.provider_type, "openai-compatible");

        preferences.multimodal_pipeline_enabled = true;
        preferences.pipeline_mode = crate::shared_types::PipelineMode::Multimodal;
        let multimodal = resolve_selection_text_provider(&credential_store, &preferences)
            .await
            .unwrap();
        assert_eq!(multimodal.provider_id, "dashscope-omni");
        assert_eq!(multimodal.provider_type, "dashscope-omni");
        assert_eq!(multimodal.model.as_deref(), Some("omni-model"));

        directory
            .mutate_channel(ChannelMutation::SetEnabled {
                kind: ChannelKind::Llm,
                id: llm_id,
                enabled: false,
            })
            .await
            .unwrap();
        let llm_error = resolve_session_provider(&credential_store, ProviderSlot::Llm, "ark")
            .await
            .unwrap_err();
        assert_eq!(llm_error.code, BackendErrorCode::InvalidState);
        let multimodal = resolve_selection_text_provider(&credential_store, &preferences)
            .await
            .unwrap();
        assert_eq!(multimodal.provider_id, "dashscope-omni");
        assert_eq!(multimodal.provider_type, "dashscope-omni");
        assert_eq!(multimodal.model.as_deref(), Some("omni-model"));
    }

    #[tokio::test]
    async fn resolve_session_providers_returns_ordered_failover_chain_and_omni_bridge() {
        let store = Arc::new(InMemoryCredentialStore::default());
        store
            .save_metadata(CredentialMetadata::from_parts(
                vec![
                    ChannelSummary {
                        id: "soniox-main".into(),
                        name: "Soniox".into(),
                        provider_type: "soniox".into(),
                        enabled: true,
                        order: 0,
                        last_test: None,
                    },
                    ChannelSummary {
                        id: "groq-disabled".into(),
                        name: "Groq Off".into(),
                        provider_type: "groq".into(),
                        enabled: false,
                        order: 1,
                        last_test: None,
                    },
                    ChannelSummary {
                        id: "whisper-backup".into(),
                        name: "Local Whisper".into(),
                        provider_type: "local-whisper".into(),
                        enabled: true,
                        order: 2,
                        last_test: None,
                    },
                    ChannelSummary {
                        id: "omni-last".into(),
                        name: "Multimodal Fallback".into(),
                        provider_type: "omni".into(),
                        enabled: true,
                        order: 3,
                        last_test: None,
                    },
                ],
                vec![],
                "",
                "",
                "",
                0,
            ))
            .await
            .unwrap();
        let credential_store: Arc<dyn CredentialStore> = store;
        let (primary, failover) =
            resolve_session_providers(&credential_store, ProviderSlot::Asr, "soniox")
                .await
                .unwrap();
        assert_eq!(primary.provider_id, "soniox-main");
        assert_eq!(failover.len(), 2);
        assert_eq!(failover[0].provider_id, "whisper-backup");
        assert_eq!(failover[1].provider_id, "omni-last");
        assert_eq!(failover[1].provider_type, "omni");

        // Manual history retranscription can explicitly pick even a disabled channel or omni.
        let disabled = resolve_specific_asr_channel(&credential_store, "groq-disabled")
            .await
            .unwrap();
        assert_eq!(disabled.provider_id, "groq-disabled");
        assert_eq!(disabled.provider_type, "groq");

        let omni = resolve_specific_asr_channel(&credential_store, "omni")
            .await
            .unwrap();
        assert_eq!(omni.provider_type, "omni");
    }
}
