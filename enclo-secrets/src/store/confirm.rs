use std::{collections::HashSet, sync::Arc, time::Duration};
use tokio::sync::{broadcast, oneshot, Mutex, RwLock};

type Waiter = (String, oneshot::Sender<Result<(), String>>);

/// Most distinct secret names shown in one pending dialog. Requests for
/// further names are denied until the dialog is answered, so a flood of
/// distinct names cannot queue an unbounded prompt.
pub const MAX_PENDING_NAMES: usize = 16;
/// Most requests waiting on the next dialog, counting repeated names.
pub const MAX_PENDING_WAITERS: usize = 256;

struct State {
    /// Accumulating waiters for the next dialog. This may be populated while
    /// another dialog is in progress.
    batch: Option<Vec<Waiter>>,
    /// Set while a confirmation dialog is visible. Only requests for names
    /// displayed in that dialog may subscribe to its result.
    inflight: Option<Inflight>,
}

struct Inflight {
    names: HashSet<String>,
    result: broadcast::Sender<Result<(), String>>,
}

impl State {
    fn inflight_result(&self, name: &str) -> Option<&broadcast::Sender<Result<(), String>>> {
        self.inflight
            .as_ref()
            .filter(|inflight| inflight.names.contains(name))
            .map(|inflight| &inflight.result)
    }
}

struct Inner {
    app_name: String,
    settings: RwLock<Settings>,
    state: Mutex<State>,
}

pub struct Confirm(Arc<Inner>);

struct Settings {
    enabled: bool,
    debounce: Duration,
}

impl Confirm {
    pub fn new(app_name: impl Into<String>, enabled: bool, debounce_ms: u64) -> Self {
        Self(Arc::new(Inner {
            app_name: app_name.into(),
            settings: RwLock::new(Settings {
                enabled,
                debounce: Duration::from_millis(debounce_ms),
            }),
            state: Mutex::new(State { batch: None, inflight: None }),
        }))
    }

    pub async fn reload(&self, enabled: bool, debounce_ms: u64) {
        let mut s = self.0.settings.write().await;
        s.enabled = enabled;
        s.debounce = Duration::from_millis(debounce_ms);
    }

    pub async fn approve(&self, name: String) -> Result<(), String> {
        let (enabled, debounce) = {
            let s = self.0.settings.read().await;
            (s.enabled, s.debounce)
        };

        if !enabled {
            return Ok(());
        }

        if let Err(error) = super::validate_secret_name(&name) {
            tracing::warn!(error, "refusing to display unsafe secret name");
            return Err(error.into());
        }

        let mut state = self.0.state.lock().await;

        // Share the visible dialog only when this exact secret was displayed.
        if let Some(tx) = state.inflight_result(&name) {
            let mut rx = tx.subscribe();
            drop(state);
            return rx.recv().await.unwrap_or_else(|_| Err("confirm dialog dropped".into()));
        }

        // Join the current debounce batch or start a new one.
        if let Some(batch) = &state.batch {
            let known = batch.iter().any(|(pending, _)| *pending == name);
            let distinct = batch
                .iter()
                .map(|(pending, _)| pending.as_str())
                .collect::<HashSet<_>>()
                .len();
            if batch.len() >= MAX_PENDING_WAITERS || (!known && distinct >= MAX_PENDING_NAMES) {
                tracing::warn!(secret = name.as_str(), "too many pending confirmations; denying");
                return Err("too many pending confirmations".into());
            }
        }
        let (tx, rx) = oneshot::channel();
        let is_first = state.batch.is_none();
        state.batch.get_or_insert_with(Vec::new).push((name, tx));
        drop(state);

        if is_first {
            let inner = Arc::clone(&self.0);
            tokio::spawn(async move {
                tokio::time::sleep(debounce).await;

                // If another dialog is visible, wait for it to finish before
                // taking the next batch. This keeps dialogs serialized while
                // allowing the pending batch to continue accumulating names.
                let (pending, itx, names) = loop {
                    let mut state = inner.state.lock().await;
                    if let Some(inflight) = &state.inflight {
                        let mut finished = inflight.result.subscribe();
                        drop(state);
                        let _ = finished.recv().await;
                        continue;
                    }

                    let pending = state.batch.take().unwrap_or_default();
                    let mut seen = HashSet::new();
                    let names: Vec<String> = pending
                        .iter()
                        .filter_map(|(name, _)| {
                            seen.insert(name.clone()).then(|| name.clone())
                        })
                        .collect();
                    let (itx, _) = broadcast::channel(64);
                    state.inflight = Some(Inflight {
                        names: names.iter().cloned().collect(),
                        result: itx.clone(),
                    });
                    break (pending, itx, names);
                };

                tracing::info!(secrets = ?names, "confirmation requested");
                let approved = run_pinentry(&inner.app_name, &names).await;
                if approved {
                    tracing::info!(secrets = ?names, "confirmation approved");
                } else {
                    tracing::info!(secrets = ?names, "confirmation denied");
                }
                let result: Result<(), String> = if approved { Ok(()) } else { Err("denied by user".into()) };

                // Clear inflight before broadcasting so new arrivals start a
                // fresh batch rather than subscribing to a stale channel.
                inner.state.lock().await.inflight = None;

                let _ = itx.send(result.clone());
                for (_, tx) in pending {
                    let _ = tx.send(result.clone());
                }
            });
        }

        rx.await.unwrap_or_else(|_| Err("confirm task dropped".into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state_with_inflight(names: &[&str]) -> State {
        let (result, _) = broadcast::channel(4);
        State {
            batch: None,
            inflight: Some(Inflight {
                names: names.iter().map(|name| (*name).to_string()).collect(),
                result,
            }),
        }
    }

    #[test]
    fn same_secret_can_share_inflight_approval() {
        let state = state_with_inflight(&["SECRET_A"]);
        assert!(state.inflight_result("SECRET_A").is_some());
    }

    #[tokio::test]
    async fn distinct_pending_names_are_bounded() {
        // A long debounce keeps the batch pending, so no dialog is shown.
        let confirm = Arc::new(Confirm::new("test", true, 60_000));
        let mut waiting = Vec::new();
        for index in 0..MAX_PENDING_NAMES {
            let confirm = Arc::clone(&confirm);
            waiting.push(tokio::spawn(async move { confirm.approve(format!("S{index}")).await }));
        }
        // Let every task join the batch.
        while confirm.0.state.lock().await.batch.as_ref().map_or(0, Vec::len) < MAX_PENDING_NAMES {
            tokio::task::yield_now().await;
        }
        let extra = tokio::time::timeout(Duration::from_secs(1), confirm.approve("EXTRA".into()))
            .await
            .expect("an excess name must be denied without waiting");
        assert!(extra.is_err());
        // A name already in the batch may still join it.
        let again = Arc::clone(&confirm);
        let joined = tokio::spawn(async move { again.approve("S0".into()).await });
        tokio::task::yield_now().await;
        assert!(!joined.is_finished());
        for task in waiting {
            task.abort();
        }
        joined.abort();
    }

    #[tokio::test]
    async fn unsafe_names_are_never_displayed() {
        let confirm = Confirm::new("test", true, 60_000);
        let result = tokio::time::timeout(
            Duration::from_secs(1),
            confirm.approve("TOKEN?note=%0AAllowed".into()),
        )
        .await
        .unwrap();
        assert!(result.is_err());
        assert!(confirm.0.state.lock().await.batch.is_none());
    }

    #[test]
    fn different_secret_cannot_share_inflight_approval() {
        let state = state_with_inflight(&["SECRET_A"]);
        assert!(state.inflight_result("SECRET_B").is_none());
    }
}

#[cfg(target_os = "macos")]
async fn run_pinentry(app_name: &str, names: &[String]) -> bool {
    let app_name = app_name.to_string();
    let names = names.to_vec();
    tokio::task::spawn_blocking(move || {
        let mut cmd = std::process::Command::new(super::helper("enclo-secret-approve-macos"));
        cmd.arg(&app_name);
        for name in &names {
            cmd.arg(name);
        }
        match cmd.status() {
            Ok(s) => match s.code() {
                Some(0) => { tracing::info!("enclo-secret-approve-macos: approved"); true }
                Some(1) => { tracing::info!("enclo-secret-approve-macos: denied"); false }
                code => {
                    tracing::error!("enclo-secret-approve-macos: unexpected exit {:?}", code);
                    false
                }
            },
            Err(e) => {
                tracing::error!("enclo-secret-approve-macos: failed to run: {e}");
                false
            }
        }
    })
    .await
    .unwrap_or_else(|_| { tracing::error!("enclo-secret-approve-macos task panicked"); false })
}

#[cfg(not(target_os = "macos"))]
async fn run_pinentry(app_name: &str, names: &[String]) -> bool {
    let list = names.iter().map(|n| format!("  {n}")).collect::<Vec<_>>().join("\n");
    let query = format!("{app_name} wants to access the following secrets:\n\n{list}\n\nAllow?");
    tokio::task::spawn_blocking(move || {
        let mut dialog = match pinentry::ConfirmationDialog::with_default_binary() {
            Some(d) => d,
            None => {
                tracing::error!("pinentry binary not found");
                return false;
            }
        };
        dialog.with_ok("Allow").with_cancel("Deny");
        match dialog.confirm(&query) {
            Ok(true) => { tracing::info!("pinentry: approved"); true }
            Ok(false) => { tracing::info!("pinentry: denied (cancelled)"); false }
            Err(e) => { tracing::info!("pinentry: denied ({})", e); false }
        }
    })
    .await
    .unwrap_or_else(|_| { tracing::error!("pinentry task panicked"); false })
}
