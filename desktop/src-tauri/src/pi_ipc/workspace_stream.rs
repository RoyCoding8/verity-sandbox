use super::parsers::PiBootstrapData;
use crate::pi_session::{PiSessionSupervisor, PiUiEvent};
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Weak};

pub(super) type WorkspaceEmitter = Arc<dyn Fn(serde_json::Value) + Send + Sync>;

#[derive(Default)]
pub(super) struct WorkspaceStream {
    pub(super) emit: Option<WorkspaceEmitter>,
    pub(super) generation: u64,
    pub(super) next_source: u64,
    pub(super) next_attempt: u64,
    pub(super) next_dialog: u64,
    pub(super) phase: WorkspacePhase,
    pub(super) confirmed: Option<PiBootstrapData>,
    pub(super) active_source: Option<u64>,
    pub(super) children: HashMap<u64, Weak<PiSessionSupervisor>>,
    pub(super) source_sessions: HashMap<u64, String>,
    pub(super) streaming_sources: HashSet<u64>,
    pub(super) staged_effects: Vec<(u64, PiUiEvent)>,
    pub(super) dialogs: HashMap<String, WorkspaceDialog>,
    pub(super) streaming: bool,
}

#[derive(Default)]
pub(super) enum WorkspacePhase {
    Connected,
    Switching {
        attempt: u64,
        after_source: u64,
    },
    #[default]
    Disconnected,
}

pub(super) struct WorkspaceDialog {
    pub(super) source: u64,
    pub(super) id: String,
    pub(super) attempt: Option<u64>,
}

impl WorkspaceStream {
    pub(super) fn send(&self, kind: &str, payload: impl Serialize) {
        if let Some(emit) = &self.emit {
            emit(serde_json::json!({
                "kind": kind,
                "generation": self.generation.to_string(),
                "attempt": match self.phase {
                    WorkspacePhase::Switching { attempt, .. } => Some(attempt),
                    _ => None,
                },
                "payload": payload,
            }));
        }
    }

    pub(super) fn send_pi(&self, event: PiUiEvent, session_id: Option<&str>) {
        if let Some(emit) = &self.emit {
            let mut envelope = serde_json::json!({
                "kind": "pi",
                "generation": self.generation.to_string(),
                "attempt": match self.phase {
                    WorkspacePhase::Switching { attempt, .. } => Some(attempt),
                    _ => None,
                },
                "payload": event,
            });
            if let Some(sid) = session_id.filter(|s| !s.trim().is_empty()) {
                if let Some(obj) = envelope.as_object_mut() {
                    obj.insert("sessionId".to_string(), serde_json::json!(sid));
                }
                if let Some(payload_obj) = envelope
                    .get_mut("payload")
                    .and_then(serde_json::Value::as_object_mut)
                {
                    payload_obj
                        .entry("sessionId".to_string())
                        .or_insert_with(|| serde_json::json!(sid));
                }
            }
            emit(envelope);
        }
    }

    pub(super) fn publish(&self) {
        let (phase, attempt) = match self.phase {
            WorkspacePhase::Connected => ("connected", None),
            WorkspacePhase::Switching { attempt, .. } => ("switching", Some(attempt)),
            WorkspacePhase::Disconnected => ("disconnected", None),
        };
        self.send(
            "workspace",
            serde_json::json!({
                "phase": phase,
                "attempt": attempt,
                "data": self.confirmed,
                "streaming": self.streaming,
            }),
        );
    }

    pub(super) fn begin(&mut self) {
        self.next_attempt += 1;
        self.phase = WorkspacePhase::Switching {
            attempt: self.next_attempt,
            after_source: self.next_source,
        };
        self.publish();
    }

    pub(super) fn check(&self, expected: u64) -> Result<(), String> {
        if self.generation != expected {
            return Err("StaleGeneration".to_string());
        }
        Ok(())
    }

    pub(super) fn bind_source_session(&mut self, source: u64, session_id: &str) {
        let trimmed = session_id.trim();
        if !trimmed.is_empty() {
            self.source_sessions.insert(source, trimmed.to_string());
        }
    }

    pub(super) fn prune_dead_children(&mut self) {
        self.children.retain(|_, child| child.upgrade().is_some());
        self.source_sessions
            .retain(|source, _| self.children.contains_key(source));
        self.streaming_sources
            .retain(|source| self.children.contains_key(source));
        self.streaming = self
            .active_source
            .is_some_and(|source| self.streaming_sources.contains(&source));
    }

    pub(super) fn forward(&mut self, source: u64, mut event: PiUiEvent) {
        let active = self.active_source == Some(source);
        let pooled_background = !active && self.source_sessions.contains_key(&source);
        let attempt = match self.phase {
            WorkspacePhase::Switching {
                attempt,
                after_source,
            } if active || source > after_source => Some(attempt),
            WorkspacePhase::Switching { .. } => return,
            _ if !active && !pooled_background => return,
            _ => None,
        };
        if let PiUiEvent::ExtensionUiRequest { id, .. } = &mut event {
            self.next_dialog += 1;
            let route = format!("{source}:{}:{id}", self.next_dialog);
            self.dialogs.insert(
                route.clone(),
                WorkspaceDialog {
                    source,
                    id: std::mem::replace(id, route),
                    attempt,
                },
            );
        } else if attempt.is_some() {
            if !active && matches!(event, PiUiEvent::ExtensionUiEffect { .. }) {
                self.staged_effects.push((source, event));
            }
            return;
        }

        let session_id = self.source_sessions.get(&source).cloned().or_else(|| {
            active
                .then(|| {
                    self.confirmed
                        .as_ref()
                        .map(|data| data.active_session_id.clone())
                })
                .flatten()
                .filter(|id| !id.is_empty())
        });

        match event {
            PiUiEvent::AgentStart { .. } | PiUiEvent::TurnStart { .. } => {
                self.streaming_sources.insert(source);
                if active {
                    self.streaming = true;
                }
            }
            PiUiEvent::AgentSettled { .. } | PiUiEvent::Error { .. } => {
                self.streaming_sources.remove(&source);
                if active {
                    self.streaming = false;
                }
            }
            PiUiEvent::ProcessExited { .. } => {
                self.streaming_sources.remove(&source);
                self.source_sessions.remove(&source);
                self.children.remove(&source);
                if active {
                    self.streaming = false;
                    self.active_source = None;
                    self.phase = WorkspacePhase::Disconnected;
                    self.publish();
                }
            }
            _ => {}
        }
        self.send_pi(event, session_id.as_deref());
    }
}
