//! Hard-delete uninstall (ADR-0161 Decision 12, issue #1760).
//!
//! Two commands: a read-only impact preview and the delete itself. The record
//! entry is removed LAST -- the commit point -- so an earlier failure leaves
//! the plugin listed and a retry (even after a restart) re-runs the idempotent
//! cleanup. Only the plugin's record-owned MCP servers and their keychain
//! accounts are touched: user-added servers, account sessions, and forked /
//! loose skills live outside the plugin root and never enter the deletion set.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use crate::mcp::config::{McpServerConfig, McpServerId};
use crate::provider::live_config::LiveProviderConfig;

use super::model::{
    PluginComponents, PluginError, PluginRecord, PluginUninstallImpact, PluginUninstallServerImpact,
};
use super::store::{lock_install_record, read_installed, write_installed};
use super::{list_plugins, qualified_skill_id, PluginListing};

/// One keychain account to clear. A field placeholder never routes to the
/// keychain at install, so it is not representable here.
struct SecretAccount {
    server_id: McpServerId,
    face: AccountFace,
    key: String,
}

#[derive(Clone, Copy)]
enum AccountFace {
    Env,
    Header,
}

/// The registry ids and keychain accounts one uninstall will clear, next to
/// the confirmation face's projection of the same set.
struct Cleanup {
    server_ids: Vec<McpServerId>,
    secrets: Vec<SecretAccount>,
    impact: PluginUninstallImpact,
}

/// Per-server accumulation across every snapshot and the live registry. A
/// server's keychain keys can differ between the record's resolved config
/// (install time) and the live entry (the user edited it since), so both are
/// unioned -- the uninstall must not strand an account either side names.
struct ServerKeys {
    declared_name: String,
    env: BTreeSet<String>,
    header: BTreeSet<String>,
}

/// Accumulate every snapshot's servers (plus the live registry's keychain key
/// lists) into one map keyed by server id; see [`ServerKeys`] for why the
/// key lists are unioned.
fn collect_server_keys(
    record: &PluginRecord,
    live: &LiveProviderConfig,
) -> BTreeMap<String, ServerKeys> {
    let live_configs: BTreeMap<String, McpServerConfig> = live
        .mcp_servers()
        .into_iter()
        .map(|server| (server.id.as_str().to_string(), server))
        .collect();

    let mut servers: BTreeMap<String, ServerKeys> = BTreeMap::new();
    let mut add = |components: &PluginComponents, active: bool| {
        for component in &components.mcp_servers {
            let entry = servers
                .entry(component.server_id.as_str().to_string())
                .or_insert_with(|| ServerKeys {
                    declared_name: component.declared_name.clone(),
                    env: BTreeSet::new(),
                    header: BTreeSet::new(),
                });
            if active {
                entry.declared_name = component.declared_name.clone();
            }
            for config in [
                component.resolved.as_ref(),
                live_configs.get(component.server_id.as_str()),
            ]
            .into_iter()
            .flatten()
            {
                entry.env.extend(config.keychain_env_keys.iter().cloned());
                entry
                    .header
                    .extend(config.keychain_header_keys.iter().cloned());
            }
        }
    };
    add(&record.components, true);
    if let Some(previous) = &record.previous {
        add(&previous.components, false);
    }
    servers
}

/// One declared name's impact row while merging servers that share a name.
#[derive(Default)]
struct NameImpact {
    env: BTreeSet<String>,
    header: BTreeSet<String>,
}

/// Group the per-id keys by declared name. Every id in the deletion set is
/// listed -- including a retained-snapshot server with no credentials -- so
/// the confirmation face never shows fewer MCP entries than the delete removes.
fn server_impact_rows(servers: &BTreeMap<String, ServerKeys>) -> Vec<PluginUninstallServerImpact> {
    let mut by_name: BTreeMap<String, NameImpact> = BTreeMap::new();
    for entry in servers.values() {
        let slot = by_name.entry(entry.declared_name.clone()).or_default();
        slot.env.extend(entry.env.iter().cloned());
        slot.header.extend(entry.header.iter().cloned());
    }
    by_name
        .into_iter()
        .map(|(declared_name, slot)| PluginUninstallServerImpact {
            declared_name,
            env_keys: slot.env.into_iter().collect(),
            header_keys: slot.header.into_iter().collect(),
        })
        .collect()
}

fn skill_runtime_ids(record: &PluginRecord) -> Vec<String> {
    let mut skills: Vec<String> = record
        .components
        .skills
        .iter()
        .map(|skill| qualified_skill_id(&record.slug, &skill.name))
        .collect();
    skills.sort();
    skills
}

/// The full deletion plan: what the dialog shows and what the delete acts on,
/// derived once so the confirmation and the execution can never disagree.
fn plan_uninstall(record: &PluginRecord, live: &LiveProviderConfig) -> Cleanup {
    let servers = collect_server_keys(record, live);
    let mut secrets = Vec::new();
    for (id, entry) in &servers {
        for key in &entry.env {
            secrets.push(SecretAccount {
                server_id: McpServerId(id.clone()),
                face: AccountFace::Env,
                key: key.clone(),
            });
        }
        for key in &entry.header {
            secrets.push(SecretAccount {
                server_id: McpServerId(id.clone()),
                face: AccountFace::Header,
                key: key.clone(),
            });
        }
    }

    Cleanup {
        server_ids: servers.keys().map(|id| McpServerId(id.clone())).collect(),
        secrets,
        impact: PluginUninstallImpact {
            plugin_id: record.id.clone(),
            display_name: record.display_name.clone(),
            skills: skill_runtime_ids(record),
            mcp_servers: server_impact_rows(&servers),
        },
    }
}

/// The confirm dialog's read-only impact list. Never writes; a stale listing
/// (the record disappeared) is a typed `PluginNotFound`.
pub fn preview_uninstall(
    plugins_root: &Path,
    id: &str,
    live: &LiveProviderConfig,
) -> Result<PluginUninstallImpact, PluginError> {
    let installed = read_installed(plugins_root)?;
    let record = installed
        .plugins
        .iter()
        .find(|plugin| plugin.id == id)
        .ok_or_else(|| PluginError::PluginNotFound(id.to_string()))?;
    Ok(plan_uninstall(record, live).impact)
}

/// Remove the plugin's whole directory. A missing directory (a partial earlier
/// attempt) is success -- every uninstall step is idempotent.
fn remove_plugin_dir(plugins_root: &Path, id: &str) -> Result<(), PluginError> {
    let dir = plugins_root.join(id);
    match fs::remove_dir_all(&dir) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(PluginError::FileFailure(format!(
            "remove plugin directory `{}` failed: {e}",
            dir.display()
        ))),
    }
}

/// Clear the planned keychain accounts. An absent entry clears as success; a
/// real keychain error surfaces (ADR-0029 trust root) so the retry can finish.
fn clear_credentials(
    live: &LiveProviderConfig,
    secrets: &[SecretAccount],
) -> Result<(), PluginError> {
    for secret in secrets {
        let result = match secret.face {
            AccountFace::Env => live.clear_mcp_secret(&secret.server_id, &secret.key),
            AccountFace::Header => live.clear_mcp_header_secret(&secret.server_id, &secret.key),
        };
        result.map_err(|e| {
            PluginError::CredentialClear(format!(
                "`{}` on server `{}`: {e}",
                secret.key, secret.server_id
            ))
        })?;
    }
    Ok(())
}

/// Hard-delete one plugin (ADR-0161 Decision 12): its whole directory (every
/// version, the retained previous one, and the data dir), its record-owned MCP
/// entries, and the keychain accounts those servers name. The record entry is
/// removed last, so any earlier failure leaves the plugin listed for a retry.
/// Missing directories / registry entries / keychain accounts are success --
/// every step is idempotent, which is what lets a half-finished uninstall
/// resume after a restart.
pub fn uninstall_plugin(
    plugins_root: &Path,
    id: &str,
    live: &LiveProviderConfig,
) -> Result<PluginListing, PluginError> {
    let _guard = lock_install_record();
    let mut installed = read_installed(plugins_root)?;
    let Some(index) = installed.plugins.iter().position(|plugin| plugin.id == id) else {
        // A stale row (another window already finished the uninstall) is a
        // no-op, mirroring the enable toggle -- the caller re-reads the
        // listing either way.
        log::warn!(target: "plugins", "uninstall: no installed plugin with id `{id}`");
        return Ok(list_plugins(plugins_root, live));
    };
    let record = installed.plugins[index].clone();
    let cleanup = plan_uninstall(&record, live);

    // 1. The package directory: every version, the retained previous version,
    //    and the plugin data dir.
    remove_plugin_dir(plugins_root, &record.id)?;

    // 2. Their keychain accounts, BEFORE the registry rows disappear: a retry
    //    re-derives the key names from the live config, so a failure must
    //    leave that config readable (a key added after install lives only
    //    there). Already-cleared accounts are idempotent.
    clear_credentials(live, &cleanup.secrets)?;

    // 3. The record-owned MCP registry entries, in one config write. Unknown
    //    ids are ignored by the registry, so a user-deleted row is not a
    //    failure.
    if !cleanup.server_ids.is_empty() {
        live.remove_mcp_servers(&cleanup.server_ids).map_err(|e| {
            PluginError::FileFailure(format!("remove plugin MCP servers failed: {e}"))
        })?;
    }

    // 4. The record entry LAST -- the commit point.
    installed.plugins.remove(index);
    write_installed(plugins_root, &installed)?;

    Ok(list_plugins(plugins_root, live))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::config::McpTransport;
    use crate::mcp::secrets::{get_mcp_header_secret, get_mcp_secret};
    use crate::plugins::model::{
        InstalledPlugins, PluginMcpComponent, PluginSkillComponent, PluginSource,
        PluginVersionSnapshot,
    };
    use crate::plugins::store::write_installed;
    use crate::provider::keychain::KeychainStore;

    fn live(root: &Path) -> LiveProviderConfig {
        crate::provider::keychain::pin_mock_keyring();
        LiveProviderConfig::new(KeychainStore::new(), root.join("app-config.json"))
    }

    fn key_list(keys: &[&str]) -> Vec<String> {
        keys.iter().map(|key| (*key).into()).collect()
    }

    fn server(id: &str, env_keys: &[&str], header_keys: &[&str]) -> McpServerConfig {
        // The header face only exists on a remote transport (a stdio server
        // carrying header secrets is refused by validation).
        let transport = if header_keys.is_empty() {
            McpTransport::stdio("/bin/srv", Vec::new())
        } else {
            McpTransport::Sse {
                url: "https://example.test/sse".into(),
                headers: BTreeMap::new(),
            }
        };
        McpServerConfig {
            id: McpServerId(id.into()),
            display_name: id.into(),
            transport,
            env: BTreeMap::new(),
            keychain_env_keys: key_list(env_keys),
            keychain_header_keys: key_list(header_keys),
            timeout_ms: None,
            enabled: true,
        }
    }

    fn component(name: &str, id: &str, resolved: Option<McpServerConfig>) -> PluginMcpComponent {
        PluginMcpComponent {
            declared_name: name.into(),
            server_id: McpServerId(id.into()),
            declaration: None,
            resolved,
        }
    }

    fn record(
        id: &str,
        servers: Vec<PluginMcpComponent>,
        previous: Option<PluginVersionSnapshot>,
    ) -> PluginRecord {
        PluginRecord {
            id: id.into(),
            slug: "data-tools".into(),
            display_name: "Data Tools".into(),
            source: PluginSource::Local("/tmp/src".into()),
            version: "0.1.0".into(),
            active_version: "0.1.0".into(),
            components: PluginComponents {
                skills: vec![PluginSkillComponent {
                    name: "sql-coach".into(),
                    description: "Coach SQL.".into(),
                    digest: String::new(),
                }],
                mcp_servers: servers,
            },
            enabled: true,
            content_digest: String::new(),
            previous,
        }
    }

    fn write(root: &Path, record: PluginRecord) {
        let mut file = InstalledPlugins::empty();
        file.plugins.push(record);
        write_installed(root, &file).expect("write record");
    }

    fn make_dir(root: &Path, id: &str) {
        fs::create_dir_all(
            root.join(id)
                .join("versions")
                .join("0.1.0")
                .join("skills")
                .join("sql-coach"),
        )
        .unwrap();
    }

    #[test]
    fn uninstall_removes_the_directory_record_servers_and_credentials() {
        let root = tempfile::tempdir().unwrap();
        let live = live(root.path());
        make_dir(root.path(), "opaque");

        let owned = server("srv-1", &["GITHUB_TOKEN"], &["X-TOKEN"]);
        live.upsert_mcp_server(owned.clone()).unwrap();
        live.set_mcp_secret(&owned.id, "GITHUB_TOKEN", "secret")
            .unwrap();
        live.set_mcp_header_secret(&owned.id, "X-TOKEN", "secret")
            .unwrap();
        let user = server("srv-user", &[], &[]);
        live.upsert_mcp_server(user.clone()).unwrap();
        write(
            root.path(),
            record(
                "opaque",
                vec![component("github", "srv-1", Some(owned.clone()))],
                None,
            ),
        );

        let impact = preview_uninstall(root.path(), "opaque", &live).expect("preview");
        assert_eq!(impact.skills, ["data-tools:sql-coach"]);
        assert_eq!(impact.mcp_servers.len(), 1);
        assert_eq!(impact.mcp_servers[0].declared_name, "github");
        assert_eq!(impact.mcp_servers[0].env_keys, ["GITHUB_TOKEN"]);
        assert_eq!(impact.mcp_servers[0].header_keys, ["X-TOKEN"]);

        let listing = uninstall_plugin(root.path(), "opaque", &live).expect("uninstall");
        assert!(listing.plugins.is_empty());
        assert!(!root.path().join("opaque").exists());
        let ids: Vec<String> = live
            .mcp_servers()
            .into_iter()
            .map(|s| s.id.as_str().to_string())
            .collect();
        assert_eq!(ids, ["srv-user"], "a user-added server is untouched");
        assert_eq!(
            get_mcp_secret(live.keychain(), &owned.id, "GITHUB_TOKEN").unwrap(),
            None
        );
        assert_eq!(
            get_mcp_header_secret(live.keychain(), &owned.id, "X-TOKEN").unwrap(),
            None
        );
    }

    #[test]
    fn a_second_uninstall_is_an_idempotent_no_op() {
        let root = tempfile::tempdir().unwrap();
        let live = live(root.path());
        make_dir(root.path(), "opaque");
        write(root.path(), record("opaque", Vec::new(), None));

        uninstall_plugin(root.path(), "opaque", &live).expect("first");
        let again = uninstall_plugin(root.path(), "opaque", &live).expect("second");
        assert!(again.plugins.is_empty());
    }

    #[test]
    fn uninstall_tolerates_a_server_row_already_deleted_from_the_registry() {
        let root = tempfile::tempdir().unwrap();
        let live = live(root.path());
        make_dir(root.path(), "opaque");
        let owned = server("srv-1", &["GITHUB_TOKEN"], &[]);
        // The user deleted the row from the MCP pane; the record still names
        // it and the keychain account survives.
        live.set_mcp_secret(&owned.id, "GITHUB_TOKEN", "secret")
            .unwrap();
        write(
            root.path(),
            record(
                "opaque",
                vec![component("github", "srv-1", Some(owned.clone()))],
                None,
            ),
        );

        uninstall_plugin(root.path(), "opaque", &live).expect("uninstall");
        assert_eq!(
            get_mcp_secret(live.keychain(), &owned.id, "GITHUB_TOKEN").unwrap(),
            None
        );
    }

    #[test]
    fn uninstall_clears_a_key_added_to_the_live_registry_after_install() {
        let root = tempfile::tempdir().unwrap();
        let live = live(root.path());
        make_dir(root.path(), "opaque");
        // At install time the server named only A; the user later added B
        // from the MCP pane, so B lives only in the live entry's key list.
        let installed_config = server("srv-1", &["A"], &[]);
        write(
            root.path(),
            record(
                "opaque",
                vec![component("github", "srv-1", Some(installed_config.clone()))],
                None,
            ),
        );
        let mut edited = installed_config;
        edited.keychain_env_keys = key_list(&["A", "B"]);
        live.upsert_mcp_server(edited).unwrap();
        live.set_mcp_secret(&McpServerId("srv-1".into()), "B", "secret")
            .unwrap();

        let impact = preview_uninstall(root.path(), "opaque", &live).expect("preview");
        assert_eq!(impact.mcp_servers[0].env_keys, ["A", "B"]);

        uninstall_plugin(root.path(), "opaque", &live).expect("uninstall");
        assert_eq!(
            get_mcp_secret(live.keychain(), &McpServerId("srv-1".into()), "B").unwrap(),
            None
        );
    }

    #[test]
    fn uninstall_clears_credentials_named_by_the_retained_previous_snapshot() {
        let root = tempfile::tempdir().unwrap();
        let live = live(root.path());
        make_dir(root.path(), "opaque");
        let previous_server = server("srv-old", &["OLD_KEY"], &[]);
        live.set_mcp_secret(&previous_server.id, "OLD_KEY", "secret")
            .unwrap();

        let previous = PluginVersionSnapshot {
            version: "0.0.9".into(),
            dir: "0.0.9".into(),
            content_digest: "old-digest".into(),
            components: PluginComponents {
                skills: Vec::new(),
                mcp_servers: vec![component(
                    "github",
                    "srv-old",
                    Some(previous_server.clone()),
                )],
            },
        };
        write(
            root.path(),
            record(
                "opaque",
                vec![component(
                    "github",
                    "srv-1",
                    Some(server("srv-1", &[], &[])),
                )],
                Some(previous),
            ),
        );

        let impact = preview_uninstall(root.path(), "opaque", &live).expect("preview");
        assert_eq!(impact.mcp_servers[0].env_keys, ["OLD_KEY"]);

        uninstall_plugin(root.path(), "opaque", &live).expect("uninstall");
        assert_eq!(
            get_mcp_secret(live.keychain(), &previous_server.id, "OLD_KEY").unwrap(),
            None
        );
    }

    #[test]
    fn preview_refuses_a_missing_record() {
        let root = tempfile::tempdir().unwrap();
        let live = live(root.path());
        let err = preview_uninstall(root.path(), "missing", &live).unwrap_err();
        assert!(matches!(err, PluginError::PluginNotFound(_)));
    }

    #[test]
    fn a_failed_record_write_keeps_the_plugin_listed_for_a_retry() {
        use crate::plugins::INSTALLED_FILE_NAME;

        let root = tempfile::tempdir().unwrap();
        let live = live(root.path());
        make_dir(root.path(), "opaque");
        let owned = server("srv-1", &["GITHUB_TOKEN"], &[]);
        live.upsert_mcp_server(owned.clone()).unwrap();
        live.set_mcp_secret(&owned.id, "GITHUB_TOKEN", "secret")
            .unwrap();
        write(
            root.path(),
            record(
                "opaque",
                vec![component("github", "srv-1", Some(owned.clone()))],
                None,
            ),
        );

        // A directory at the record's atomic-write temp path fails the LAST
        // step after the directory, registry entry, and keychain account are
        // already gone; the record must survive so a retry can finish.
        let blocker = root.path().join(format!("{INSTALLED_FILE_NAME}.tmp"));
        fs::create_dir_all(&blocker).unwrap();
        let err = uninstall_plugin(root.path(), "opaque", &live).expect_err("record write fails");
        assert!(
            err.to_string().contains("write plugin record failed"),
            "got: {err}"
        );
        assert_eq!(read_installed(root.path()).unwrap().plugins.len(), 1);
        assert!(live.mcp_servers().is_empty(), "the partial cleanup ran");
        assert_eq!(
            get_mcp_secret(live.keychain(), &owned.id, "GITHUB_TOKEN").unwrap(),
            None
        );

        fs::remove_dir_all(&blocker).unwrap();
        let listing = uninstall_plugin(root.path(), "opaque", &live).expect("retry completes");
        assert!(listing.plugins.is_empty());
    }
}
