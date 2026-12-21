use crate::models::Provider;

use super::homes;
use super::{ProviderDescriptor, SessionProvider};

struct ProviderCatalogEntry {
    kind: Provider,
    key: &'static str,
    label: &'static str,
    descriptor: &'static dyn ProviderDescriptor,
    build_runtime: fn() -> Option<Box<dyn SessionProvider>>,
}

// Each runtime is the provider's primary instance plus its instances for the
// configured extra homes (`homes::runtime`).

fn build_claude_runtime() -> Option<Box<dyn SessionProvider>> {
    use crate::providers::claude::ClaudeProvider;
    homes::runtime(ClaudeProvider::new(), |home| {
        [ClaudeProvider::with_home(home.to_path_buf())]
    })
}

fn build_codex_runtime() -> Option<Box<dyn SessionProvider>> {
    use crate::providers::codex::CodexProvider;
    homes::runtime(CodexProvider::new(), |home| {
        [CodexProvider::with_home(home.to_path_buf())]
    })
}

fn build_antigravity_runtime() -> Option<Box<dyn SessionProvider>> {
    use crate::providers::antigravity::AntigravityProvider;
    homes::runtime(AntigravityProvider::new(), |home| {
        [AntigravityProvider::with_home(home.to_path_buf())]
    })
}

fn build_opencode_runtime() -> Option<Box<dyn SessionProvider>> {
    use crate::providers::opencode::OpenCodeProvider;
    homes::runtime(OpenCodeProvider::new(), OpenCodeProvider::for_home)
}

fn build_kimi_runtime() -> Option<Box<dyn SessionProvider>> {
    use crate::providers::kimi::KimiProvider;
    homes::runtime(KimiProvider::new(), |home| [KimiProvider::for_home(home)])
}

fn build_cursor_runtime() -> Option<Box<dyn SessionProvider>> {
    use crate::providers::cursor::CursorProvider;
    homes::runtime(CursorProvider::new(), |home| {
        [CursorProvider::with_home(home.to_path_buf())]
    })
}

fn build_cc_mirror_runtime() -> Option<Box<dyn SessionProvider>> {
    use crate::providers::cc_mirror::CcMirrorProvider;
    homes::runtime(CcMirrorProvider::new(), |home| {
        [CcMirrorProvider::for_home(home)]
    })
}

fn build_pi_runtime() -> Option<Box<dyn SessionProvider>> {
    use crate::providers::pi::PiProvider;
    homes::runtime(PiProvider::new(), |home| {
        [PiProvider::with_home(home.to_path_buf())]
    })
}

fn build_grok_runtime() -> Option<Box<dyn SessionProvider>> {
    use crate::providers::grok::GrokProvider;
    homes::runtime(GrokProvider::new(), |home| [GrokProvider::for_home(home)])
}

fn build_dsh_runtime() -> Option<Box<dyn SessionProvider>> {
    use crate::providers::dsh::DshProvider;
    homes::runtime(DshProvider::new(), |home| [DshProvider::for_home(home)])
}

fn build_mcode_runtime() -> Option<Box<dyn SessionProvider>> {
    use crate::providers::mcode::McodeProvider;
    homes::runtime(McodeProvider::new(), |home| [McodeProvider::for_home(home)])
}

fn build_copilot_runtime() -> Option<Box<dyn SessionProvider>> {
    use crate::providers::copilot::CopilotProvider;
    homes::runtime(CopilotProvider::new(), |home| {
        [CopilotProvider::for_home(home)]
    })
}

fn build_commandcode_runtime() -> Option<Box<dyn SessionProvider>> {
    use crate::providers::commandcode::CommandCodeProvider;
    homes::runtime(CommandCodeProvider::new(), |home| {
        [CommandCodeProvider::for_home(home)]
    })
}

fn build_qoder_runtime() -> Option<Box<dyn SessionProvider>> {
    use crate::providers::qoder::QoderProvider;
    homes::runtime(QoderProvider::new(), |home| [QoderProvider::for_home(home)])
}

fn provider_entry(provider: &Provider) -> &'static ProviderCatalogEntry {
    // Exhaustive match: a new Provider variant fails to compile until added.
    // Indices must stay in lock-step with PROVIDER_CATALOG; enforced by
    // `provider_entry_indices_match_catalog` below.
    match provider {
        Provider::Claude => &PROVIDER_CATALOG[0],
        Provider::Codex => &PROVIDER_CATALOG[1],
        Provider::Antigravity => &PROVIDER_CATALOG[2],
        Provider::OpenCode => &PROVIDER_CATALOG[3],
        Provider::Kimi => &PROVIDER_CATALOG[4],
        Provider::Cursor => &PROVIDER_CATALOG[5],
        Provider::CcMirror => &PROVIDER_CATALOG[6],
        Provider::Pi => &PROVIDER_CATALOG[7],
        Provider::Grok => &PROVIDER_CATALOG[8],
        Provider::Dsh => &PROVIDER_CATALOG[9],
        Provider::Mcode => &PROVIDER_CATALOG[10],
        Provider::Copilot => &PROVIDER_CATALOG[11],
        Provider::CommandCode => &PROVIDER_CATALOG[12],
        Provider::Qoder => &PROVIDER_CATALOG[13],
    }
}

static PROVIDER_KINDS: [Provider; 14] = [
    Provider::Claude,
    Provider::Codex,
    Provider::Antigravity,
    Provider::OpenCode,
    Provider::Kimi,
    Provider::Cursor,
    Provider::CcMirror,
    Provider::Pi,
    Provider::Grok,
    Provider::Dsh,
    Provider::Mcode,
    Provider::Copilot,
    Provider::CommandCode,
    Provider::Qoder,
];

static PROVIDER_CATALOG: [ProviderCatalogEntry; 14] = [
    ProviderCatalogEntry {
        kind: Provider::Claude,
        key: "claude",
        label: "Claude Code",
        descriptor: &crate::providers::claude::Descriptor,
        build_runtime: build_claude_runtime,
    },
    ProviderCatalogEntry {
        kind: Provider::Codex,
        key: "codex",
        label: "Codex",
        descriptor: &crate::providers::codex::Descriptor,
        build_runtime: build_codex_runtime,
    },
    ProviderCatalogEntry {
        kind: Provider::Antigravity,
        key: "antigravity",
        label: "Antigravity",
        descriptor: &crate::providers::antigravity::Descriptor,
        build_runtime: build_antigravity_runtime,
    },
    ProviderCatalogEntry {
        kind: Provider::OpenCode,
        key: "opencode",
        label: "OpenCode",
        descriptor: &crate::providers::opencode::Descriptor,
        build_runtime: build_opencode_runtime,
    },
    ProviderCatalogEntry {
        kind: Provider::Kimi,
        key: "kimi",
        label: "Kimi Code",
        descriptor: &crate::providers::kimi::Descriptor,
        build_runtime: build_kimi_runtime,
    },
    ProviderCatalogEntry {
        kind: Provider::Cursor,
        key: "cursor",
        label: "Cursor CLI",
        descriptor: &crate::providers::cursor::Descriptor,
        build_runtime: build_cursor_runtime,
    },
    ProviderCatalogEntry {
        kind: Provider::CcMirror,
        key: "cc-mirror",
        label: "CC-Mirror",
        descriptor: &crate::providers::cc_mirror::Descriptor,
        build_runtime: build_cc_mirror_runtime,
    },
    ProviderCatalogEntry {
        kind: Provider::Pi,
        key: "pi",
        label: "Pi",
        descriptor: &crate::providers::pi::Descriptor,
        build_runtime: build_pi_runtime,
    },
    ProviderCatalogEntry {
        kind: Provider::Grok,
        key: "grok",
        label: "Grok Build",
        descriptor: &crate::providers::grok::Descriptor,
        build_runtime: build_grok_runtime,
    },
    ProviderCatalogEntry {
        kind: Provider::Dsh,
        key: "dsh",
        label: "DSH",
        descriptor: &crate::providers::dsh::Descriptor,
        build_runtime: build_dsh_runtime,
    },
    ProviderCatalogEntry {
        kind: Provider::Mcode,
        key: "mcode",
        label: "MiniMax Code",
        descriptor: &crate::providers::mcode::Descriptor,
        build_runtime: build_mcode_runtime,
    },
    ProviderCatalogEntry {
        kind: Provider::Copilot,
        key: "copilot",
        label: "GitHub Copilot",
        descriptor: &crate::providers::copilot::Descriptor,
        build_runtime: build_copilot_runtime,
    },
    ProviderCatalogEntry {
        kind: Provider::CommandCode,
        key: "commandcode",
        label: "Command Code",
        descriptor: &crate::providers::commandcode::Descriptor,
        build_runtime: build_commandcode_runtime,
    },
    ProviderCatalogEntry {
        kind: Provider::Qoder,
        key: "qoder",
        label: "Qoder",
        descriptor: &crate::providers::qoder::Descriptor,
        build_runtime: build_qoder_runtime,
    },
];

impl Provider {
    pub fn label(&self) -> &'static str {
        provider_entry(self).label
    }

    pub fn key(&self) -> &'static str {
        provider_entry(self).key
    }

    pub fn parse(s: &str) -> Option<Provider> {
        PROVIDER_CATALOG
            .iter()
            .find(|entry| entry.key == s)
            .map(|entry| entry.kind.clone())
    }

    pub fn parse_strict(s: &str) -> anyhow::Result<Provider> {
        Self::parse(s).ok_or_else(|| anyhow::anyhow!("unknown provider: '{s}'"))
    }

    pub fn all() -> &'static [Provider] {
        &PROVIDER_KINDS
    }

    /// Get the descriptor for this provider (static metadata).
    pub fn descriptor(&self) -> &'static dyn ProviderDescriptor {
        provider_entry(self).descriptor
    }

    pub fn build_runtime(&self) -> Option<Box<dyn SessionProvider>> {
        (provider_entry(self).build_runtime)()
    }

    pub fn require_runtime(&self) -> anyhow::Result<Box<dyn SessionProvider>> {
        self.build_runtime()
            .ok_or_else(|| anyhow::anyhow!("provider unavailable: {}", self.key()))
    }

    /// Parse a display key (as produced by `descriptor().display_key()`) back to a provider and label.
    /// Handles cc-mirror variants like "cc-mirror:cczai" → (CcMirror, "cczai").
    pub fn parse_display_key(display_key: &str) -> Option<(Provider, String)> {
        // Direct match: covers most providers
        if let Some(p) = Provider::parse(display_key) {
            let label = p.label().to_string();
            return Some((p, label));
        }
        // Custom formats: e.g. "cc-mirror:variant"
        for p in Provider::all() {
            if let Some(label) = p.descriptor().try_parse_display_key(display_key) {
                return Some((p.clone(), label));
            }
        }
        None
    }
}

pub fn all_runtimes() -> Vec<Box<dyn SessionProvider>> {
    Provider::all()
        .iter()
        .filter_map(|provider| {
            let runtime = provider.build_runtime();
            if runtime.is_none() {
                log::warn!(
                    "provider {} unavailable: HOME could not be resolved",
                    provider.key()
                );
            }
            runtime
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_entry_indices_match_catalog() {
        // Guards against reordering `PROVIDER_CATALOG` without updating the
        // exhaustive match in `provider_entry` (and vice versa).
        for kind in Provider::all() {
            let entry = provider_entry(kind);
            assert_eq!(
                &entry.kind, kind,
                "provider_entry({kind:?}) returned entry with kind {:?}",
                entry.kind
            );
        }
    }

    #[test]
    fn test_parse_display_key() {
        // Regular providers
        assert_eq!(
            Provider::parse_display_key("claude"),
            Some((Provider::Claude, "Claude Code".to_string()))
        );
        assert_eq!(
            Provider::parse_display_key("codex"),
            Some((Provider::Codex, "Codex".to_string()))
        );
        // CC-Mirror variants
        assert_eq!(
            Provider::parse_display_key("cc-mirror:cczai"),
            Some((Provider::CcMirror, "cczai".to_string()))
        );
        // Unknown
        assert_eq!(Provider::parse_display_key("unknown"), None);
    }

    #[test]
    fn test_display_key_roundtrip() {
        // Regular providers roundtrip through parse_display_key
        for p in Provider::all() {
            if *p == Provider::CcMirror {
                continue;
            }
            let key = p.descriptor().display_key(None);
            let parsed = Provider::parse_display_key(&key);
            assert!(parsed.is_some(), "display_key roundtrip failed for {:?}", p);
            assert_eq!(parsed.unwrap().0, *p);
        }
        let key = Provider::CcMirror.descriptor().display_key(Some("cczai"));
        let parsed = Provider::parse_display_key(&key);
        assert_eq!(parsed, Some((Provider::CcMirror, "cczai".to_string())));
    }

    #[test]
    fn test_descriptor_sort_order_unique() {
        let mut orders: Vec<u32> = Provider::all()
            .iter()
            .map(|p| p.descriptor().sort_order())
            .collect();
        orders.sort();
        orders.dedup();
        assert_eq!(
            orders.len(),
            Provider::all().len(),
            "sort_order values must be unique"
        );
    }
}
