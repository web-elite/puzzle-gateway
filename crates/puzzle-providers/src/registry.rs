//! Adapter registry: maps configured providers onto provider implementations.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use puzzle_core::domain::{ProviderConfig, ProviderKind};
use puzzle_core::{Error, Result};

use crate::mock::MockProvider;
use crate::openai_compat::OpenAiCompatibleProvider;
use crate::openrouter::OpenRouterProvider;
use crate::Provider;

pub struct ProviderRegistry {
    providers: HashMap<String, Arc<dyn Provider>>,
    timeout: Duration,
    allow_private: bool,
    allow_mock: bool,
}

impl ProviderRegistry {
    pub fn new(timeout: Duration, allow_private: bool, allow_mock: bool) -> Self {
        Self {
            providers: HashMap::new(),
            timeout,
            allow_private,
            allow_mock,
        }
    }

    /// Builds an adapter for `config`. Invalid configuration is reported, not
    /// silently skipped, so a broken provider is visible in diagnostics.
    pub fn register(&mut self, config: &ProviderConfig) -> Result<()> {
        let provider: Arc<dyn Provider> = match config.kind {
            ProviderKind::Mock => {
                if !self.allow_mock {
                    return Err(Error::Forbidden(
                        "the mock provider is disabled; set PUZZLE_ENABLE_MOCK_PROVIDER=true to use it"
                            .into(),
                    ));
                }
                Arc::new(MockProvider::new())
            }
            ProviderKind::OpenAiCompatible => Arc::new(OpenAiCompatibleProvider::new(
                config.clone(),
                self.timeout,
                self.allow_private,
            )?),
            ProviderKind::OpenRouter => Arc::new(OpenRouterProvider::new(
                config.clone(),
                self.timeout,
                self.allow_private,
            )?),
        };
        self.providers.insert(config.slug.clone(), provider);
        Ok(())
    }

    pub fn get(&self, slug: &str) -> Option<Arc<dyn Provider>> {
        self.providers.get(slug).cloned()
    }

    pub fn list(&self) -> Vec<Arc<dyn Provider>> {
        let mut all: Vec<_> = self.providers.values().cloned().collect();
        all.sort_by(|a, b| a.slug().cmp(b.slug()));
        all
    }

    pub fn slugs(&self) -> Vec<String> {
        let mut slugs: Vec<String> = self.providers.keys().cloned().collect();
        slugs.sort();
        slugs
    }

    pub fn len(&self) -> usize {
        self.providers.len()
    }

    pub fn is_empty(&self) -> bool {
        self.providers.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mock_provider_requires_an_explicit_opt_in() {
        let mut registry = ProviderRegistry::new(Duration::from_secs(5), false, false);
        let config = ProviderConfig::new("mock", "Mock", ProviderKind::Mock, "mock://local");
        assert!(registry.register(&config).is_err());

        let mut registry = ProviderRegistry::new(Duration::from_secs(5), false, true);
        registry.register(&config).unwrap();
        assert_eq!(registry.slugs(), vec!["mock".to_string()]);
    }

    #[test]
    fn invalid_base_urls_are_rejected_at_registration() {
        let mut registry = ProviderRegistry::new(Duration::from_secs(5), false, false);
        let config = ProviderConfig::new(
            "local",
            "Local",
            ProviderKind::OpenAiCompatible,
            "http://localhost:11434/v1",
        );
        assert!(registry.register(&config).is_err());
    }
}
