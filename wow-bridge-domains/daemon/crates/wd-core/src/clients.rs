//! External IPC client liveness, role metadata, and WoW App binding registry.

use std::collections::BTreeMap;

use wd_types::ExternalClientInfo;

use crate::store::now_unix_ns;
use crate::subscriptions::SubscriptionManager;
use crate::write_arbiter::WriteArbiter;

#[derive(Debug, Clone)]
struct TrackedClient {
    client_id: u64,
    client_name: String,
    sdk_version: String,
    role: String,
    /// `app_id -> auto_stop_on_disconnect`
    bound_apps: BTreeMap<String, bool>,
    connected_at_ns: u64,
}

/// Tracks connected external IPC clients and manages App binding ref-counts for disconnect cleanup.
#[derive(Debug, Default)]
pub struct ClientTracker {
    clients: BTreeMap<u64, TrackedClient>,
}

impl ClientTracker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn on_connected(&mut self, client_id: u64, client_name: String, sdk_version: String) {
        self.clients.insert(
            client_id,
            TrackedClient {
                client_id,
                client_name,
                sdk_version,
                role: "client".to_string(),
                bound_apps: BTreeMap::new(),
                connected_at_ns: now_unix_ns(),
            },
        );
    }

    /// Ensure an entry exists even if an `Ext` message arrives in a unit test without `Connected`.
    fn ensure_client(&mut self, client_id: u64) -> &mut TrackedClient {
        self.clients.entry(client_id).or_insert_with(|| TrackedClient {
            client_id,
            client_name: format!("client-{client_id}"),
            sdk_version: String::new(),
            role: "client".to_string(),
            bound_apps: BTreeMap::new(),
            connected_at_ns: now_unix_ns(),
        })
    }

    pub fn client_name(&self, client_id: u64) -> String {
        self.clients
            .get(&client_id)
            .map(|c| c.client_name.clone())
            .unwrap_or_else(|| format!("client-{client_id}"))
    }

    pub fn set_role(&mut self, client_id: u64, role: String) {
        self.ensure_client(client_id).role = role;
    }

    pub fn bind_app(&mut self, client_id: u64, app_id: String, auto_stop_on_disconnect: bool) {
        self.ensure_client(client_id)
            .bound_apps
            .insert(app_id, auto_stop_on_disconnect);
    }

    pub fn unbind_app(&mut self, client_id: u64, app_id: &str) {
        if let Some(c) = self.clients.get_mut(&client_id) {
            c.bound_apps.remove(app_id);
        }
    }

    pub fn bound_apps(&self, client_id: u64) -> Vec<String> {
        self.clients
            .get(&client_id)
            .map(|c| c.bound_apps.keys().cloned().collect())
            .unwrap_or_default()
    }

    /// Remove `client_id` and return all `app_id`s that requested `auto_stop_on_disconnect`
    /// and are no longer bound by any other surviving client.
    pub fn on_disconnected(&mut self, client_id: u64) -> Vec<String> {
        let Some(removed) = self.clients.remove(&client_id) else {
            return Vec::new();
        };

        let mut to_stop = Vec::new();
        for (app_id, auto_stop) in removed.bound_apps {
            if !auto_stop {
                continue;
            }
            let still_bound = self
                .clients
                .values()
                .any(|other| other.bound_apps.contains_key(&app_id));
            if !still_bound {
                to_stop.push(app_id);
            }
        }
        to_stop
    }

    /// Produce sorted `ExternalClientInfo` list for `core.external_clients` & `domain.info`.
    pub fn snapshot(
        &self,
        subs: &SubscriptionManager,
        arbiter: &WriteArbiter,
    ) -> Vec<ExternalClientInfo> {
        self.clients
            .values()
            .map(|c| ExternalClientInfo {
                client_id: c.client_id,
                client_name: c.client_name.clone(),
                sdk_version: c.sdk_version.clone(),
                role: c.role.clone(),
                bound_apps: c.bound_apps.keys().cloned().collect(),
                subscribed_domains: subs.subscribed_domains(c.client_id),
                interactive_leases: arbiter.client_lease_count(c.client_id),
                connected_at_ns: c.connected_at_ns,
            })
            .collect()
    }
}
