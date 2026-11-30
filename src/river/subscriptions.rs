use super::*;
use crate::model::{OutputState, query::workspace_rows};
use std::collections::BTreeMap;

#[derive(Default)]
pub(super) struct Published {
    snapshot: Value,
    // Inputs to the two list projections. Ordinary window changes need neither list rebuilt.
    assignments: Vec<(u32, Option<OutputId>)>,
    logical_outputs: BTreeMap<OutputId, OutputState>,
}

impl RiverApp {
    pub(super) fn subscribe(&mut self, client: &Rc<IpcClient>, topics: Vec<SubscribeTopic>) {
        let snap = &self.published.snapshot;
        let revision = Revision {
            instance: &self.state.instance_id,
            number: snap["revision"].as_u64().unwrap(),
        };
        self.ipc
            .register_subscription(client, topics, revision, snap.clone());
    }

    pub(super) fn publish_changes(&mut self) {
        let initialized = !self.published.snapshot.is_null();
        if !std::mem::take(&mut self.txn.managed) && initialized && !self.output_ctl.report_dirty {
            self.published.snapshot["revision"] = self.state.revision.into();
            return;
        }
        let mut next = self.query(QueryKind::State);
        next["config_generation"] = self.config_gen.into();
        let logical_changed = self.state.outputs != self.published.logical_outputs;
        let assignments = || {
            self.state
                .workspaces
                .iter()
                .map(|(&n, ws)| (n, ws.assigned_output))
        };
        if !initialized
            || logical_changed
            || assignments().ne(self.published.assignments.iter().copied())
        {
            next["workspaces"] = workspace_rows(&self.state, false);
            self.published.assignments = assignments().collect();
        }
        let physical_changed = std::mem::take(&mut self.output_ctl.report_dirty);
        if !initialized
            || logical_changed
            || physical_changed
            || next["focused_output"] != self.published.snapshot["focused_output"]
        {
            next["outputs"] = self.query(QueryKind::Outputs);
        }
        if logical_changed {
            self.published
                .logical_outputs
                .clone_from(&self.state.outputs);
        }

        // Only changed topics get a record. An omitted list retains its last committed value.
        let snapshot = &mut self.published.snapshot;
        use SubscribeTopic::*;
        for (topic, name, keys) in [
            (Focus, "focus", &["focused_window"][..]),
            (Workspace, "workspace", &["focused_workspace", "workspaces"]),
            (Output, "output", &["focused_output", "outputs"]),
            (Lock, "lock", &["locked"]),
            (Passthrough, "passthrough", &["passthrough"]),
            (Config, "config", &["config_generation"]),
            (Modifiers, "modifiers", &["active_modifiers", "mod_mask"]),
        ] {
            if keys
                .iter()
                .any(|&k| next.get(k).is_some_and(|v| v != &snapshot[k]))
            {
                let data = keys
                    .iter()
                    .map(|&k| (k.to_owned(), next.get(k).unwrap_or(&snapshot[k]).clone()))
                    .collect();
                self.ipc
                    .publish_event(topic, name, self.state.ipc_revision(), Value::Object(data));
            }
        }
        for key in ["workspaces", "outputs"] {
            if next.get(key).is_none() {
                next[key] = snapshot[key].take();
            }
        }
        *snapshot = next;
    }
}
