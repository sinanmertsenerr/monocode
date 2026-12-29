use monocode_core::agent::{Approval, Control, Settings};
use monocode_core::{
    provider::{self, Event, Kind, Request},
    store::{Session, Store},
    transcript::{Row, Transcript},
};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;
pub(crate) mod contributions;
#[cfg(all(test, unix))]
mod follow_up_tests;
mod handoff;
#[cfg(all(test, unix))]
mod handoff_tests;
mod persistence;
pub(crate) mod remote;
mod visual_capture;
mod visual_discovery;
#[cfg(all(test, unix))]
mod visual_tests;
use persistence::PendingSave;
pub(crate) type Database = Arc<Mutex<Store>>;
struct TurnInput {
    summary: Session,
    prompt: String,
    settings: Settings,
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct LiveSpeedSnapshot {
    pub(crate) reading: f64,
    pub(crate) average: Option<f64>,
    pub(crate) actively_writing: bool,
    pub(crate) tool_running: bool,
}

pub(crate) struct Update {
    pub(crate) worktree_cwd: Option<String>,
    pub(crate) commands: Option<Vec<provider::NativeCommand>>,
    pub(crate) provider_turn_id: Option<String>,
    pub(crate) turn_ready: bool,
    pub(crate) follow_up_delivered: Vec<String>,
    pub(crate) follow_up_errors: Vec<(String, String)>,
    /// Mid-turn messages the turn ended before taking. They stay queued and
    /// go as the next turn, without an error.
    pub(crate) follow_up_deferred: Vec<String>,
    /// A remote send that found the host already running a turn: the message
    /// (text, files, internal) joins the queue and steers that turn when it can.
    pub(crate) requeue: Option<(String, Vec<std::path::PathBuf>, bool)>,
    /// Whether remote commands still wait for a host receipt, when that changed.
    pub(crate) outbox_pending: Option<bool>,
    pub(crate) delivered: Option<String>,
    pub(crate) start: usize,
    pub(crate) rows: Vec<Row>,
    pub(crate) provider_id: Option<String>,
    pub(crate) model: Option<String>,
    pub(crate) config_model: Option<String>,
    pub(crate) config_settings: Option<std::collections::HashMap<String, String>>,
    /// A reasoning level the provider applied itself, as Claude's `/effort`.
    pub(crate) config_effort: Option<String>,
    /// A title the host changed since the last update; never written back.
    pub(crate) title: Option<String>,
    /// The name the provider gave the conversation itself (agy). It replaces
    /// only the first-message placeholder, never a manual name.
    pub(crate) provider_title: Option<String>,
    pub(crate) context: Option<monocode_core::context::Usage>,
    pub(crate) metrics: Option<monocode_core::agent::TurnMetrics>,
    /// Worker-measured active-writing token rate for the settled turn.
    pub(crate) output_rate: Option<f64>,
    /// Live worker-measured speed snapshot during local streaming, or `None`
    /// before the first reading and on remote updates.
    pub(crate) live_speed: Option<LiveSpeedSnapshot>,
    pub(crate) usage_limit: Option<monocode_core::usage::Limit>,
    /// The tasks a yielded turn still waits on, when that changed.
    pub(crate) background: Option<Vec<provider::BackgroundTask>>,
    /// Live Antigravity `/swarm` state snapshot, when present or updated.
    pub(crate) swarm: Option<monocode_core::tool::swarm::SwarmState>,
    pub(crate) approvals: Vec<Approval>,
    pub(crate) approvals_resolved: Vec<String>,
    pub(crate) questions: Vec<monocode_core::agent::Question>,
    pub(crate) questions_resolved: Vec<String>,
    pub(crate) handoff: Option<Option<monocode_core::agent::Handoff>>,
    /// Remote host stream detached after transient poll retries exhausted.
    pub(crate) detached: bool,
    /// Desktop-side remote launch/dispatch failure appended as an error row.
    pub(crate) error_row: Option<String>,
    /// Live host-published orchestration summary mirrored onto Desktop UI.
    pub(crate) orchestration: Option<serde_json::Value>,
    pub(crate) status: String,
    pub(crate) finished: bool,
}
fn publish(
    tx: &async_channel::Sender<Update>,
    cancel: &AtomicBool,
    mut update: Update,
) -> Result<(), String> {
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err("Stopped".into());
        }
        match tx.try_send(update) {
            Ok(()) => return Ok(()),
            Err(async_channel::TrySendError::Closed(_)) => return Err("Window closed".into()),
            Err(async_channel::TrySendError::Full(value)) => update = value,
        }
        std::thread::sleep(Duration::from_millis(4));
    }
}
pub(crate) fn locked(store: &Database) -> Result<std::sync::MutexGuard<'_, Store>, String> {
    store
        .lock()
        .map_err(|_| "Native session store unavailable".into())
}

/// Event-driven active-writing token-rate tracker for a single worker turn.
/// Counts assistant text, reasoning, and growing tool-call input arguments
/// while immediately pausing on tool execution, approvals, questions, and
/// interjection/steer boundaries so sub-1.5s waits never inflate writing time.
#[derive(Default)]
struct TurnSpeedTracker {
    speed: monocode_core::speed::StreamSpeed,
    total_tokens: f64,
    tool_tokens: std::collections::HashMap<String, f64>,
    running_tools: std::collections::HashSet<String>,
}

impl TurnSpeedTracker {
    fn on_text(&mut self, text: &str, now: std::time::Instant) {
        let delta = monocode_core::speed::estimate_tokens(text);
        if delta > 0.0 {
            self.total_tokens += delta;
            self.speed.sample(self.total_tokens, now);
        }
    }

    fn on_tool(&mut self, tool: &monocode_core::tool::ToolCall, now: std::time::Instant) {
        if tool.is_compaction() {
            self.running_tools.remove(&tool.id);
            self.speed.pause();
            return;
        }
        if tool.state == monocode_core::tool::ToolState::Running {
            self.running_tools.insert(tool.id.clone());
        } else {
            self.running_tools.remove(&tool.id);
        }
        let already_seen = self.tool_tokens.contains_key(&tool.id);
        let tokens = monocode_core::speed::tool_input_tokens(tool);
        if already_seen
            && (tool.state != monocode_core::tool::ToolState::Running || !tool.output.is_empty())
        {
            self.speed.pause();
            if let Some(prev) = self.tool_tokens.get_mut(&tool.id)
                && tokens > *prev
            {
                self.total_tokens += tokens - *prev;
                *prev = tokens;
            }
            return;
        }
        let prev = self.tool_tokens.entry(tool.id.clone()).or_insert(0.0);
        if tokens > *prev {
            self.total_tokens += tokens - *prev;
            *prev = tokens;
            self.speed.sample(self.total_tokens, now);
            if tool.state != monocode_core::tool::ToolState::Running || !tool.output.is_empty() {
                self.speed.pause();
            }
        } else {
            self.speed.pause();
        }
    }

    fn pause(&mut self) {
        self.speed.pause();
    }

    fn live_reading(&self) -> Option<LiveSpeedSnapshot> {
        let reading = self
            .speed
            .reading()
            .and_then(monocode_core::speed::valid_rate)?;
        Some(LiveSpeedSnapshot {
            reading,
            average: self
                .speed
                .average()
                .and_then(monocode_core::speed::valid_rate),
            actively_writing: self.speed.is_actively_writing(),
            tool_running: !self.running_tools.is_empty(),
        })
    }

    fn finish(&mut self, now: std::time::Instant) -> Option<f64> {
        self.speed
            .finish(Some(self.total_tokens), now)
            .and_then(monocode_core::speed::valid_rate)
    }
}

pub(crate) fn run_turn(
    summary: Session,
    prompt: String,
    settings: Settings,
    controls: std::sync::mpsc::Receiver<Control>,
    store: Database,
    cancel: Arc<AtomicBool>,
    tx: async_channel::Sender<Update>,
) {
    if summary.cwd.starts_with("remote://") {
        remote::run(summary, prompt, settings, controls, store, cancel, tx);
        return;
    }
    run_turn_using(
        TurnInput {
            summary,
            prompt,
            settings,
        },
        controls,
        store,
        cancel,
        tx,
        provider::resolve,
    );
}

fn run_turn_using(
    input: TurnInput,
    controls: std::sync::mpsc::Receiver<Control>,
    store: Database,
    cancel: Arc<AtomicBool>,
    tx: async_channel::Sender<Update>,
    resolve_binary: impl FnOnce(Kind) -> Option<std::path::PathBuf>,
) {
    let TurnInput {
        summary,
        prompt,
        mut settings,
    } = input;
    if settings.account.root.is_none() && settings.account.id != monocode_core::accounts::DEFAULT {
        settings.account.root = locked(&store)
            .ok()
            .and_then(|s| s.data_dir().map(std::path::Path::to_path_buf));
    }
    let source_account = settings.account.id.clone();
    let user_request = prompt.clone();
    let mut transcript = Transcript::default();
    let mut history_loaded = false;
    let shared = locked(&store)
        .map(|s| s.uses_monocode_schema())
        .unwrap_or(false);
    let mut pending = PendingSave::new(shared, std::time::Instant::now());
    pending.own_context(&summary.provider, &source_account);
    let mut initial_delivery = None;
    let mut accepted_messages = Vec::new();
    let mut provider_id = summary.provider_id.clone();
    let mut turn_start = 0;
    let mut turn_receipt: Option<(usize, monocode_core::agent::TurnInfo)> = None;
    let mut mono_fingerprint = None;
    let mut visual_introduction = None;
    let mut capture = None;
    let mut prepared_handoff = None;
    let mut handoff_accepted = false;
    // SessionReview's recorded turn: its project and id, once the baseline is taken.
    let mut checkpoint: Option<(String, String)> = None;
    let mut created_worktree = None;
    let mut context = locked(&store)
        .ok()
        .and_then(|s| s.context_usage(summary.id).ok().flatten())
        .unwrap_or_default();
    let mut usage_limit = None;
    let mut saw_active_swarm = false;
    let mut turn_speed = TurnSpeedTracker::default();
    let result = (|| {
        if let Some(reason) = locked(&store)?.edit_recovery_reason(summary.id)? {
            return Err(reason);
        }
        if settings.worktree_removed {
            return Err("Select a branch or worktree to continue this conversation.".into());
        }
        if settings.account.id != monocode_core::accounts::DEFAULT
            && !locked(&store)?
                .provider_accounts()?
                .exists(Kind::from_id(&summary.provider), &settings.account.id)
        {
            return Err(
                "This provider account was removed. Choose another account to continue.".into(),
            );
        }
        transcript = locked(&store)?.load(summary.id)?;
        history_loaded = true;
        turn_start = transcript.rows.len();
        settings.operator_enabled |= settings.operator;
        settings.orchestrator_enabled |= settings.orchestrator;
        settings.operator_enabled |= settings.orchestrator_enabled;
        let mut persisted = settings.clone();
        persisted.handoff = None;
        // These modes belong to this turn, not the next composer draft.
        persisted.plan = false;
        persisted.operator = false;
        persisted.orchestrator = false;
        let start = transcript.begin(if settings.internal_message {
            "mono-system"
        } else {
            "user"
        });
        if let Some(at) = settings
            .turn_model
            .as_ref()
            .and_then(|turn| turn.started_at)
        {
            transcript.rows[start].sent_at = Some(at);
        }
        if settings.mono.is_some()
            && let Some(at) = settings.mono_sent_at
        {
            transcript.rows[start].sent_at = Some(at);
        }
        let started_at = transcript.rows[start].sent_at;
        transcript.append(&prompt);
        transcript.attach_files(&settings.attachments);
        // Show the working receipt while connecting, before the first token.
        transcript.begin("assistant");
        // Keep the already painted prompt in the failure replay even if saving
        // the turn's configuration fails before its first transcript write.
        locked(&store)?.configure_agent(summary.id, &summary.provider, &persisted)?;
        locked(&store)?.write_rows_with_message(
            summary.id,
            start,
            &transcript.rows[start..],
            settings.mono_message_id.as_deref(),
        )?;
        let mut info =
            settings
                .turn_model
                .clone()
                .unwrap_or_else(|| monocode_core::agent::TurnInfo {
                    provider: summary.provider.clone(),
                    model_id: settings.model.clone(),
                    ..Default::default()
                });
        info.started_at = info.started_at.or(started_at);
        // The receipt's key follows all continuation rows of the prompt.
        let turn = transcript
            .rows
            .iter()
            .rposition(Row::is_prompt)
            .map_or(0, |at| at + 1);
        persistence::save_turn_receipt(&store, summary.id, turn, info.clone())?;
        turn_receipt = Some((turn, info));
        initial_delivery = settings.mono_message_id.clone();
        let creating_worktree = settings.new_worktree && settings.worktree_cwd.is_none();
        publish(
            &tx,
            &cancel,
            Update {
                worktree_cwd: None,
                commands: None,
                provider_turn_id: None,
                turn_ready: false,
                follow_up_delivered: Vec::new(),
                follow_up_errors: Vec::new(),
                follow_up_deferred: Vec::new(),
                requeue: None,
                outbox_pending: None,
                delivered: settings.mono_message_id.clone(),
                start,
                rows: transcript.rows[start..].to_vec(),
                provider_id: None,
                model: None,
                config_model: None,
                config_settings: None,
                config_effort: None,
                title: None,
                provider_title: None,
                context: None,
                metrics: None,
                output_rate: None,
                live_speed: None,
                usage_limit: None,
                background: None,
                swarm: None,
                approvals: Vec::new(),
                approvals_resolved: Vec::new(),
                questions: Vec::new(),
                questions_resolved: Vec::new(),
                handoff: None,
                detached: false,
                error_row: None,
                orchestration: None,
                status: if creating_worktree {
                    "Creating worktree…"
                } else if settings.pending_provider_switch.is_some() {
                    "Preparing handoff…"
                } else {
                    "Connecting…"
                }
                .into(),
                finished: false,
            },
        )?;
        if creating_worktree {
            let path = monocode_core::git::create_worktree(
                std::path::Path::new(&summary.cwd),
                settings.worktree_base.as_deref().unwrap_or("HEAD"),
                summary.id,
            )?;
            let cwd = path.to_string_lossy().into_owned();
            created_worktree = Some(cwd.clone());
            settings.worktree_cwd = Some(cwd.clone());
            settings.new_worktree = false;
            {
                let store = locked(&store)?;
                let mut persisted = store.agent_settings(summary.id)?.unwrap_or_default();
                persisted.worktree_cwd = Some(cwd.clone());
                persisted.new_worktree = false;
                store.save_agent_settings(summary.id, &persisted)?;
            }
            publish(
                &tx,
                &cancel,
                Update {
                    worktree_cwd: Some(cwd),
                    commands: None,
                    provider_turn_id: None,
                    turn_ready: false,
                    follow_up_delivered: Vec::new(),
                    follow_up_errors: Vec::new(),
                    follow_up_deferred: Vec::new(),
                    requeue: None,
                    outbox_pending: None,
                    delivered: None,
                    start: transcript.rows.len(),
                    rows: Vec::new(),
                    provider_id: None,
                    model: None,
                    config_model: None,
                    config_settings: None,
                    config_effort: None,
                    title: None,
                    provider_title: None,
                    context: None,
                    metrics: None,
                    output_rate: None,
                    live_speed: None,
                    usage_limit: None,
                    background: None,
                    swarm: None,
                    approvals: Vec::new(),
                    approvals_resolved: Vec::new(),
                    questions: Vec::new(),
                    questions_resolved: Vec::new(),
                    handoff: None,
                    detached: false,
                    error_row: None,
                    orchestration: None,
                    status: "Connecting…".into(),
                    finished: false,
                },
            )?;
        }
        if let Some(source) = settings.pending_provider_switch.take() {
            // The turn's first step: the outgoing model's recap can take a while.
            let mut transfer = monocode_core::tool::ToolCall::new(
                "provider-handoff",
                monocode_core::tool::HANDOFF,
            );
            let from = if source.model_label.is_empty() {
                Kind::from_id(&source.from).label()
            } else {
                source.model_label.as_str()
            };
            transfer.input = serde_json::json!({ "from": from }).to_string();
            let transfer_row = transcript.begin("tool");
            transcript.rows[transfer_row].text =
                serde_json::to_string(&transfer).map_err(|e| e.to_string())?;
            pending.changed(transfer_row);
            publish(
                &tx,
                &cancel,
                Update {
                    worktree_cwd: None,
                    commands: None,
                    provider_turn_id: None,
                    turn_ready: false,
                    follow_up_delivered: Vec::new(),
                    follow_up_errors: Vec::new(),
                    follow_up_deferred: Vec::new(),
                    requeue: None,
                    outbox_pending: None,
                    delivered: None,
                    start: transfer_row,
                    rows: transcript.rows[transfer_row..].to_vec(),
                    provider_id: None,
                    model: None,
                    config_model: None,
                    config_settings: None,
                    config_effort: None,
                    title: None,
                    provider_title: None,
                    context: None,
                    metrics: None,
                    output_rate: None,
                    live_speed: None,
                    usage_limit: None,
                    background: None,
                    swarm: None,
                    approvals: Vec::new(),
                    approvals_resolved: Vec::new(),
                    questions: Vec::new(),
                    questions_resolved: Vec::new(),
                    handoff: None,
                    detached: false,
                    error_row: None,
                    orchestration: None,
                    status: "Preparing handoff…".into(),
                    finished: false,
                },
            )?;
            let root = locked(&store)?.data_dir().map(std::path::Path::to_path_buf);
            let prepared = handoff::prepare(
                summary.id,
                &source,
                settings.worktree_cwd.as_deref().unwrap_or(&summary.cwd),
                &user_request,
                &transcript.rows[..turn_start],
                root,
                cancel.clone(),
            );
            transfer.state = if cancel.load(Ordering::Relaxed) {
                monocode_core::tool::ToolState::Cancelled
            } else {
                monocode_core::tool::ToolState::Completed
            };
            transcript.rows[transfer_row].text =
                serde_json::to_string(&transfer).map_err(|e| e.to_string())?;
            pending.changed(transfer_row);
            settings.handoff = Some(prepared.clone());
            prepared_handoff = Some(prepared.clone());
            provider_id = None;
            {
                let store = locked(&store)?;
                store.reset_provider_id(summary.id)?;
                let mut persisted = store.agent_settings(summary.id)?.unwrap_or_default();
                persisted.pending_provider_switch = None;
                persisted.handoff = Some(prepared.clone());
                store.save_agent_settings(summary.id, &persisted)?;
            }
            publish(
                &tx,
                &cancel,
                Update {
                    worktree_cwd: None,
                    commands: None,
                    provider_turn_id: None,
                    turn_ready: false,
                    follow_up_delivered: Vec::new(),
                    follow_up_errors: Vec::new(),
                    follow_up_deferred: Vec::new(),
                    requeue: None,
                    outbox_pending: None,
                    delivered: None,
                    start: transfer_row,
                    rows: transcript.rows[transfer_row..].to_vec(),
                    provider_id: None,
                    model: None,
                    config_model: None,
                    config_settings: None,
                    config_effort: None,
                    title: None,
                    provider_title: None,
                    context: None,
                    metrics: None,
                    output_rate: None,
                    live_speed: None,
                    usage_limit: None,
                    background: None,
                    swarm: None,
                    approvals: Vec::new(),
                    approvals_resolved: Vec::new(),
                    questions: Vec::new(),
                    questions_resolved: Vec::new(),
                    handoff: Some(Some(prepared)),
                    detached: false,
                    error_row: None,
                    orchestration: None,
                    status: "Connecting…".into(),
                    finished: false,
                },
            )?;
        }
        let kind = Kind::parse(&summary.provider)
            .ok_or_else(|| format!("Unknown provider: {}", summary.provider))?;
        let binary = resolve_binary(kind).ok_or_else(|| {
            format!(
                "{} Set MONOCODE_{}_BINARY to choose a different path.",
                kind.unavailable_hint(),
                kind.id().to_uppercase()
            )
        })?;
        // These providers parse slash arguments themselves. App context before
        // the command would turn it into an ordinary message instead.
        let prompt = settings.prepared_prompt.take().unwrap_or(prompt);
        let asked = prompt.clone();
        let raw_native_command = (matches!(kind, Kind::Omp | Kind::Devin | Kind::Hermes)
            && provider::native_prompt(kind, &prompt)
                .trim_start()
                .starts_with('/'))
            || (kind == Kind::Antigravity && provider::is_antigravity_swarm_command(&prompt));
        let prompt = if raw_native_command {
            prompt
        } else if let Some(mono) = &settings.mono {
            let files = monocode_core::mono::load_files(&mono.root, &mono.mono)?;
            let rotated = provider_id.is_some() && context.ratio().is_some_and(|r| r >= 0.8);
            if rotated {
                provider_id = None;
                locked(&store)?.reset_provider_id(summary.id)?;
            }
            let receipt = locked(&store)?.setting(&format!("mono-context:{}", summary.id))?;
            let rules = monocode_core::mono::files::content_hash(
                &monocode_core::mono::instructions(&mono.mono, &mono.executable),
            );
            let held_rules = receipt
                .as_deref()
                .and_then(|r| serde_json::from_str::<serde_json::Value>(r).ok())
                .and_then(|r| r["rules"].as_str().map(str::to_owned));
            let added = monocode_core::mono::context(
                &mono.mono,
                &files,
                &mono.executable,
                monocode_core::mono::rules_in_system(
                    kind,
                    provider_id.is_some(),
                    held_rules.as_deref(),
                    &rules,
                ),
            );
            let fingerprint = monocode_core::mono::files::content_hash(&added);
            mono_fingerprint = Some((fingerprint.clone(), rules.clone()));
            let expected =
                serde_json::json!({"provider":provider_id,"hash":fingerprint,"rules":rules})
                    .to_string();
            let intro = if provider_id.is_none() || receipt.as_deref() != Some(&expected) {
                added
            } else {
                String::new()
            };
            let brief = if provider_id.is_none() && turn_start > 0 {
                monocode_core::mono::rotation_brief(&transcript.rows[..turn_start])
            } else {
                String::new()
            };
            let prompt = if let Some(handoff) = &settings.handoff {
                monocode_core::response::wrap_any_handoff(handoff, &prompt)
            } else {
                prompt
            };
            // Outside the hashed context, so the clock never resends it.
            let now = chrono::Local::now().format("%A %-d %B %Y, %H:%M");
            let wrapped = format!("{intro}\n\n{brief}\n\n<local_time>{now}</local_time>\n{prompt}");
            if kind == Kind::Hermes {
                same_prompt_again(summary.id, &asked, wrapped)
            } else {
                wrapped
            }
        } else if let Some(handoff) = &settings.handoff {
            let wrapped = monocode_core::response::wrap_any_handoff(handoff, &prompt);
            let branches = kind == Kind::Hermes
                && provider_id.is_none()
                && handoff
                    .continued
                    .as_ref()
                    .is_some_and(|source| source.fork.is_some());
            if branches {
                // Hermes copies the source's history into the new session, so
                // the request goes alone; the recap waits in case it cannot.
                settings.fork_fallback_prompt = Some(wrapped);
                prompt
            } else {
                wrapped
            }
        } else if provider_id.is_none() && turn_start > 0 {
            let mut history = String::new();
            for row in transcript.rows[..turn_start]
                .iter()
                .rev()
                .filter(|r| matches!(r.role.as_str(), "user" | "assistant"))
            {
                if history.len() + row.text.len() > 32_000 {
                    break;
                }
                history = format!("{}: {}\n\n{history}", row.role, row.text);
            }
            format!(
                "Continue this conversation, using the prior messages as context.\n\n{history}\nCurrent user message:\n{prompt}"
            )
        } else {
            prompt
        };
        let cwd = settings.worktree_cwd.as_deref().unwrap_or(&summary.cwd);
        if settings.mono.is_none()
            && cwd != "~"
            && let Some(store) = monocode_core::checkpoint::store()
        {
            let id = monocode_core::checkpoint::new_turn_id();
            let session = summary.id.to_string();
            // Capture errors are persisted and shown in the review.
            let _ = store.exclusive(|store| {
                // An interrupted turn continues with this session's edit evidence.
                store.capture(&session, cwd, &edited_paths(&transcript.rows[..turn_start]))?;
                store.begin_turn(&session, cwd, &id)
            });
            checkpoint = Some((cwd.to_owned(), id));
        }
        let mut prompt = provider::prepare_prompt(kind, &prompt, cwd, &settings.attachments)?;
        if !raw_native_command && prompt.contains("@note:") {
            let notes = locked(&store)?.notes()?;
            for note in notes {
                let token = format!("@note:{}", note.id);
                if prompt
                    .lines()
                    .filter(|line| !line.trim_start().starts_with('>'))
                    .flat_map(str::split_whitespace)
                    .any(|word| word.trim_end_matches([',', '.', ';']) == token)
                {
                    prompt = format!(
                        "Referenced note: {}\n<note>\n{}\n</note>\n\n{prompt}",
                        note.title,
                        monocode_core::response::limit(&note.body, 64_000)
                    );
                }
            }
        }
        let app_mcp = kind.supports_thread_app_mcp()
            && !summary.cwd.starts_with("remote://")
            && monocode_core::mono::bridge::thread_app_access(&settings);
        if !raw_native_command && settings.master {
            // Its first turn carries the instructions; later ones a reminder.
            let first = !transcript.rows[..turn_start].iter().any(|r| r.is_prompt());
            prompt = format!("{}\n\n{prompt}", monocode_core::master::context(first));
        } else if !raw_native_command && settings.orchestrator_enabled {
            let cli = std::env::current_exe().map_err(|e| e.to_string())?;
            prompt = format!(
                "{}\n\n{prompt}",
                monocode_core::orchestration::lead_context_for(
                    &shlex_quote(&cli.to_string_lossy()),
                    settings.orchestrator,
                    app_mcp,
                )
            );
        } else if !raw_native_command && offers_delegation(&settings, &summary.cwd) {
            let cli = std::env::current_exe().map_err(|e| e.to_string())?;
            prompt = format!(
                "{}\n\n{prompt}",
                monocode_core::orchestration::delegation_hint_for(
                    &shlex_quote(&cli.to_string_lossy()),
                    app_mcp,
                )
            );
        }
        if !raw_native_command
            && settings.operator_enabled
            && !settings.orchestrator_enabled
            && !settings.master
        {
            let cli = shlex_quote(
                &std::env::current_exe()
                    .map_err(|e| e.to_string())?
                    .to_string_lossy(),
            );
            let how = if app_mcp {
                format!(
                    "Use your `app` tool (MCP server `monocode_app`, passing `action` and `input`); prefer it over shell commands, and fall back to `{cli} app ACTION --json JSON` only if it is unavailable."
                )
            } else {
                format!("Use the CLI: {cli} app ACTION --json JSON.")
            };
            prompt = format!(
                "You have MonoCode Operator app access across local projects. {how} Supported actions: projects.list {{}}, models.list {{}}, sessions.list {{project?,allProjects?,query?,limit?,offset?}}, sessions.search {{query,project?,limit?}}, sessions.read {{sessionId,project?,view?,before?,limit?,maxChars?,charOffset?}}, sessions.start {{prompt,project?,harness?,model?,title?,draft?,reveal?}}, sessions.send {{sessionId,prompt,project?,mode?}}, sessions.draft {{sessionId,prompt,project?}}, sessions.stop/archive/delete {{sessionId,project?}}, folders.list {{project?}}, folders.move {{sessionId,folderId?,newFolderName?,project?}}, notes.list {{project?,allProjects?,limit?,offset?}}, notes.read {{id,project?}}, notes.write {{id?,title?,body?,tags?,project?}}, worktrees.list {{project?}}, worktrees.create {{branch,base?,existing?,project?}}. sessionId accepts numeric IDs, MonoCode session IDs, or harness/provider session IDs. App credentials are in the environment; never print them. Respect the user’s request and selected access policy.\n\n{prompt}",
            );
        }
        // Every foreground session receives an independent visual capability.
        // This happens after configuration was persisted, and Settings' env is
        // transport-only, so credentials never enter saved conversation settings.
        let visual_bridge = if !settings.text_only && !raw_native_command {
            Some(monocode_core::visual_bridge::Server::start(summary.id)?)
        } else {
            None
        };
        if let Some(visual_bridge) = &visual_bridge {
            let executable = std::env::current_exe().map_err(|e| e.to_string())?;
            settings
                .environment
                .extend(visual_bridge.environment(&executable));
            visual_introduction = visual_discovery::Discovery::prepare(
                &*locked(&store)?,
                summary.id,
                kind,
                &settings.account.id,
                provider_id.as_deref(),
                &executable,
            )?;
            if let Some(discovery) = &visual_introduction {
                prompt = discovery.prepend(prompt);
            }
        }
        let request = Request {
            kind,
            binary,
            cwd: settings
                .worktree_cwd
                .as_deref()
                .unwrap_or(&summary.cwd)
                .into(),
            prompt,
            provider_id: provider_id.clone(),
            model: settings.model.clone(),
            settings,
        };
        capture = visual_bridge
            .as_ref()
            .and_then(|_| visual_capture::Capture::new(&store, summary.id, &request));
        if let Some(capture) = &mut capture {
            capture.advance(&transcript.rows[turn_start..]);
        }
        let mut tool_rows = std::collections::HashMap::new();
        // The running-work list attributes the provider and its tools to this session.
        let result = monocode_core::process::owned_by(summary.id, || {
            provider::run_with_controls(request, cancel.clone(), Some(controls), |events| {
                // Cancellation freezes the transcript, even while the native
                // provider drains its interrupt acknowledgement.
                if cancel.load(Ordering::Relaxed) {
                    return Err("Stopped".into());
                }
                if let Some(capture) = &mut capture {
                    capture.retry();
                }
                let publications = visual_bridge
                    .as_ref()
                    .map(|bridge| bridge.drain())
                    .unwrap_or_default();
                if events.is_empty() && publications.is_empty() {
                    return Ok(());
                }
                let mut start = transcript.rows.len();
                let mut status = "Streaming…".to_string();
                let mut changed_id = None;
                let mut model = None;
                let mut config_model = None;
                let mut config_settings = None;
                let mut config_effort = None;
                let mut context_changed = false;
                let mut metrics = None;
                let mut background = None;
                let mut swarm = None;
                let mut approvals = Vec::new();
                let mut approvals_resolved = Vec::new();
                let mut questions = Vec::new();
                let mut questions_resolved = Vec::new();
                let mut handoff = None;
                let mut turn_ready = false;
                let mut follow_up_delivered = Vec::new();
                let mut follow_up_errors = Vec::new();
                let mut boundary = false;
                let mut commands = None;
                let mut provider_turn_id = None;
                let mut provider_title = None;
                for event in events {
                    match event {
                        Event::Commands(discovered) => commands = Some(discovered),
                        Event::TurnId(id) => {
                            if let Some((_, info)) = &mut turn_receipt {
                                info.provider_turn_id = Some(id.clone());
                            }
                            provider_turn_id = Some(id);
                        }
                        Event::Ready => {
                            turn_ready = true;
                            boundary = true;
                            if prepared_handoff.is_some() && !handoff_accepted {
                                handoff_accepted = true;
                                handoff = Some(None);
                                let store = locked(&store)?;
                                let mut persisted =
                                    store.agent_settings(summary.id)?.unwrap_or_default();
                                persisted.handoff = None;
                                store.save_agent_settings(summary.id, &persisted)?;
                            }
                        }
                        Event::FollowUp(message) => {
                            turn_speed.pause();
                            let at = transcript.begin(if message.internal {
                                "mono-system"
                            } else {
                                "user"
                            });
                            transcript.rows[at].sent_at =
                                message.sent_at.or(transcript.rows[at].sent_at);
                            start = start.min(at);
                            transcript.append(&message.text);
                            transcript.attach_files(&message.attachments);
                            // Paint the working receipt with the accepted steer,
                            // even when the provider has no new output yet.
                            transcript.begin("assistant");
                            let turn = transcript
                                .rows
                                .iter()
                                .rposition(Row::is_prompt)
                                .map_or(0, |at| at + 1);
                            pending.accept(
                                &store,
                                summary.id,
                                at,
                                &transcript,
                                &message.id,
                                std::time::Instant::now(),
                            )?;
                            if let Some(capture) = &mut capture {
                                capture.advance(&transcript.rows[turn_start..]);
                            }
                            if let Some((root_turn, root)) = &turn_receipt {
                                // A steer keeps its send time and model identity,
                                // while timing/metrics belong to the original run.
                                let steer = monocode_core::agent::TurnInfo {
                                    joined_turn: Some(*root_turn),
                                    provider: root.provider.clone(),
                                    model: root.model.clone(),
                                    model_id: root.model_id.clone(),
                                    provider_turn_id: root.provider_turn_id.clone(),
                                    ..Default::default()
                                };
                                persistence::save_turn_receipt(&store, summary.id, turn, steer)?;
                            }
                            accepted_messages.push(message.id.clone());
                            follow_up_delivered.push(message.id);
                        }
                        Event::FollowUpFailed { id, error } => follow_up_errors.push((id, error)),
                        Event::BeginAssistant => {
                            if transcript
                                .rows
                                .last()
                                .is_none_or(|r| r.role != "assistant" || !r.text.is_empty())
                            {
                                let at = transcript.begin("assistant");
                                start = start.min(at);
                                pending.changed(at);
                            }
                        }
                        Event::Text(text) => {
                            turn_speed.on_text(&text, std::time::Instant::now());
                            if transcript.rows.last().is_none_or(|r| r.role != "assistant") {
                                start = start.min(transcript.begin("assistant"));
                            }
                            let at = transcript.append(&text);
                            start = start.min(at);
                            pending.changed(at);
                        }
                        Event::Reasoning(text) => {
                            if text.is_empty() {
                                continue;
                            }
                            turn_speed.on_text(&text, std::time::Instant::now());
                            if transcript.rows.last().is_none_or(|r| r.role != "reasoning") {
                                start = start.min(transcript.begin("reasoning"));
                            }
                            let at = transcript.append(&text);
                            start = start.min(at);
                            pending.changed(at);
                        }
                        Event::Tool(tool) => {
                            turn_speed.on_tool(&tool, std::time::Instant::now());
                            if tool.is_compaction() {
                                status = if tool.state == monocode_core::tool::ToolState::Running {
                                    "Compacting context…"
                                } else {
                                    "Working…"
                                }
                                .into();
                            }
                            let ix = *tool_rows
                                .entry(tool.id.clone())
                                .or_insert_with(|| transcript.begin("tool"));
                            transcript.rows[ix].text =
                                serde_json::to_string(&tool).map_err(|e| e.to_string())?;
                            start = start.min(ix);
                            pending.changed(ix);
                            contributions::record(&store, summary.id, &summary.cwd, &tool);
                        }
                        Event::SessionId(id) => {
                            if provider_id.as_ref() != Some(&id) {
                                let store = locked(&store)?;
                                let mut settings =
                                    store.agent_settings(summary.id)?.unwrap_or_default();
                                if let Some(pending) = settings.pending_provider_switch.as_mut()
                                    && pending.from == summary.provider
                                    && pending.account.id == source_account
                                {
                                    pending.provider_id = Some(id.clone());
                                    store.save_agent_settings(summary.id, &settings)?;
                                } else if settings.account.id == source_account
                                    && store.sessions()?.iter().any(|session| {
                                        session.id == summary.id
                                            && session.provider == summary.provider
                                    })
                                {
                                    store.provider_id(summary.id, &id)?;
                                }
                                provider_id = Some(id.clone());
                                changed_id = Some(id);
                            }
                        }
                        Event::Title(title) => provider_title = Some(title),
                        Event::Model(id) => model = Some(id),
                        Event::ConfigChanged {
                            model: changed_model,
                            model_settings,
                            effort: changed_effort,
                        } => {
                            let store = locked(&store)?;
                            let mut settings =
                                store.agent_settings(summary.id)?.unwrap_or_default();
                            if let Some(pending) = settings.pending_provider_switch.as_mut()
                                && pending.from == summary.provider
                                && pending.account.id == source_account
                            {
                                if let Some(id) = &changed_model {
                                    pending.model = Some(id.clone());
                                }
                                pending.model_settings.extend(model_settings.clone());
                                if changed_effort.is_some() {
                                    pending.effort = changed_effort.clone();
                                }
                            } else if settings.account.id == source_account
                                && store.sessions()?.iter().any(|session| {
                                    session.id == summary.id && session.provider == summary.provider
                                })
                            {
                                if let Some(id) = &changed_model {
                                    settings.model = Some(id.clone());
                                }
                                settings.model_settings.extend(model_settings.clone());
                                if changed_effort.is_some() {
                                    settings.effort = changed_effort.clone();
                                }
                            }
                            store.save_agent_settings(summary.id, &settings)?;
                            if changed_effort.is_some() {
                                config_effort = changed_effort;
                            }
                            if changed_model.is_some() {
                                model = changed_model.clone();
                                config_model = changed_model;
                            }
                            config_settings
                                .get_or_insert_with(std::collections::HashMap::new)
                                .extend(model_settings);
                        }
                        Event::Interjection {
                            text,
                            custom_type,
                            severity,
                        } => {
                            turn_speed.pause();
                            let note = monocode_core::transcript::Interjection {
                                text,
                                custom_type,
                                severity,
                            };
                            let at = transcript.begin("interjection");
                            transcript
                                .append(&serde_json::to_string(&note).map_err(|e| e.to_string())?);
                            start = start.min(at);
                            pending.changed(at);
                            boundary = true;
                        }
                        Event::Metrics(reading) => {
                            if let Some((_, info)) = &mut turn_receipt {
                                info.metrics = Some(reading);
                            }
                            metrics = Some(reading);
                        }
                        Event::Context { used, window } => {
                            context.merge(used, window);
                            context_changed = true;
                            pending.context_changed();
                        }
                        Event::Approval(approval) => {
                            turn_speed.pause();
                            status = "Waiting for approval".into();
                            approvals.push(approval);
                            boundary = true;
                        }
                        Event::ApprovalResolved(id) => {
                            approvals_resolved.push(id);
                            boundary = true;
                        }
                        Event::Question(question) => {
                            turn_speed.pause();
                            status = "Waiting for your answer".into();
                            questions.push(question);
                            boundary = true;
                        }
                        Event::QuestionResolved(id) => {
                            questions_resolved.push(id);
                            boundary = true;
                        }
                        Event::Status(text) => status = text,
                        Event::Background(tasks) => background = Some(tasks),
                        Event::Swarm(state) => {
                            if state.is_active() {
                                saw_active_swarm = true;
                            }
                            swarm = Some(*state);
                        }
                        Event::UsageLimited(limit) => usage_limit = Some(limit),
                        Event::Done => {
                            turn_speed.pause();
                            status = "Ready".into();
                            boundary = true;
                        }
                    }
                    // Only accepted steers reach here. Empty deltas and edits
                    // to an existing tool row never reopen a completed message.
                    if let Some(capture) = &mut capture {
                        capture.advance(&transcript.rows[turn_start..]);
                    }
                }
                let mut published_at = Vec::with_capacity(publications.len());
                for publication in &publications {
                    let document =
                        serde_json::to_string(&publication.document).map_err(|e| e.to_string())?;
                    let at = transcript.begin("visual");
                    published_at.push(transcript.rows[at].sent_at);
                    transcript.append(&document);
                    start = start.min(at);
                    pending.changed(at);
                    boundary = true;
                }
                if !publications.is_empty()
                    && let Some(capture) = &mut capture
                {
                    capture.advance(&transcript.rows[turn_start..]);
                }
                let now = std::time::Instant::now();
                let publication_result = (|| {
                    if pending.due(boundary, now) {
                        pending.flush(&store, summary.id, &transcript, &context, now)?;
                    }
                    publish(
                        &tx,
                        &cancel,
                        Update {
                            worktree_cwd: None,
                            commands,
                            provider_turn_id,
                            turn_ready,
                            follow_up_delivered,
                            follow_up_errors,
                            follow_up_deferred: Vec::new(),
                            requeue: None,
                            outbox_pending: None,
                            delivered: None,
                            start,
                            rows: transcript.rows[start..].to_vec(),
                            provider_id: changed_id,
                            model,
                            config_model,
                            config_settings,
                            config_effort,
                            title: None,
                            provider_title,
                            context: context_changed.then_some(context),
                            metrics,
                            output_rate: None,
                            live_speed: turn_speed.live_reading(),
                            usage_limit: None,
                            background,
                            swarm,
                            approvals,
                            approvals_resolved,
                            questions,
                            questions_resolved,
                            handoff,
                            detached: false,
                            error_row: None,
                            orchestration: None,
                            status,
                            finished: false,
                        },
                    )
                })();
                // A tool succeeds only after both durable storage and the live
                // transcript update have accepted the visual.
                let deadline = std::time::Instant::now() + Duration::from_millis(1500);
                for (publication, at) in publications.into_iter().zip(published_at) {
                    let result = publication_result
                        .as_ref()
                        .map(|_| {
                            visual_capture::receipt(
                                capture.as_mut(),
                                &publication.document,
                                at,
                                publication.files,
                                deadline.saturating_duration_since(std::time::Instant::now()),
                            )
                        })
                        .map_err(Clone::clone);
                    let _ = publication.reply.send(result);
                }
                publication_result
            })
        });
        if result.is_ok()
            && let Some((fingerprint, rules)) = &mono_fingerprint
        {
            locked(&store)?.save_setting(
                &format!("mono-context:{}", summary.id),
                &serde_json::json!({"provider":provider_id,"hash":fingerprint,"rules":rules})
                    .to_string(),
            )?;
        }
        if result.is_ok()
            && !cancel.load(Ordering::Relaxed)
            && let Some(discovery) = &visual_introduction
        {
            discovery.remember(&*locked(&store)?, provider_id.as_deref())?;
        }
        result
    })();
    let cancelled =
        cancel.load(Ordering::Relaxed) || result.as_ref().is_err_and(|error| error == "Stopped");
    let handoff = prepared_handoff.map(|mut ready| {
        if handoff_accepted {
            None
        } else {
            // This accepted user message never reached the incoming provider.
            // Carry it with the ready packet when the user continues later.
            if !user_request.trim().is_empty() {
                ready
                    .brief
                    .push_str("\n\nAfter the switch, before this message, the user also sent:\n\n");
                ready.brief.push_str(&user_request);
            }
            Some(ready)
        }
    });
    let handoff_save = if let Some(ready) = &handoff {
        locked(&store).and_then(|store| {
            let mut persisted = store.agent_settings(summary.id)?.unwrap_or_default();
            persisted.pending_provider_switch = None;
            persisted.handoff = ready.clone();
            store.save_agent_settings(summary.id, &persisted)
        })
    } else {
        Ok(())
    };
    // A storage error or cancelled publish can leave this turn's latest rows
    // unseen by the UI. Replay the turn on failure before sending an error or
    // settled tools; starting after those missing rows would abort in patch().
    let mut final_start = if result.is_err() {
        turn_start
    } else {
        transcript.rows.len()
    };
    for (ix, row) in transcript.rows.iter_mut().enumerate().skip(turn_start) {
        if row.role != "tool" {
            continue;
        }
        if let Ok(mut tool) = serde_json::from_str::<monocode_core::tool::ToolCall>(&row.text)
            && tool.state == monocode_core::tool::ToolState::Running
        {
            tool.state = if cancelled {
                monocode_core::tool::ToolState::Cancelled
            } else {
                monocode_core::tool::ToolState::Failed
            };
            if tool.output.is_empty() {
                tool.output = if cancelled {
                    "Cancelled".into()
                } else {
                    result.as_ref().err().cloned().unwrap_or_else(|| {
                        "No completion result was received before the turn ended.".into()
                    })
                };
            }
            row.text = serde_json::to_string(&tool).unwrap();
            final_start = final_start.min(ix);
        }
    }
    if let Some((cwd, id)) = &checkpoint
        && let Some(store) = monocode_core::checkpoint::store()
    {
        // The provider has exited, so this snapshot is the turn's settled result.
        let session = summary.id.to_string();
        let _ = store.exclusive(|store| {
            store.capture(&session, cwd, &edited_paths(&transcript.rows[turn_start..]))?;
            store.finish_turn(&session, cwd, id)
        });
    }
    let mut settled = false;
    let (start, rows, mut status) = if !history_loaded {
        // A rejected preflight has no row baseline. Writing an error at row 0
        // would replace a real conversation's first saved message.
        (
            0,
            Vec::new(),
            if cancelled {
                "Ready".into()
            } else {
                result
                    .err()
                    .unwrap_or_else(|| "Conversation was not loaded".into())
            },
        )
    } else if let Err(error) = result
        && !cancelled
    {
        let start = final_start.min(transcript.begin("error"));
        transcript.append(&error);
        pending.changed(start);
        let error = match pending.flush(
            &store,
            summary.id,
            &transcript,
            &context,
            std::time::Instant::now(),
        ) {
            Ok(()) => error,
            Err(storage) => format!("{error} · Saving failed: {storage}"),
        };
        (start, transcript.rows[start..].to_vec(), error)
    } else {
        if final_start < transcript.rows.len() {
            pending.changed(final_start);
        }
        let status = pending
            .flush(
                &store,
                summary.id,
                &transcript,
                &context,
                std::time::Instant::now(),
            )
            .map(|_| {
                settled = !cancelled;
                "Ready".into()
            })
            .unwrap_or_else(|error| format!("Saving failed: {error}"));
        (final_start, transcript.rows[final_start..].to_vec(), status)
    };
    let worker_output_rate = turn_speed.finish(std::time::Instant::now());
    if let Some(capture) = capture {
        let skipped = capture.finish(&transcript.rows[turn_start..], settled);
        if skipped > 0 {
            status = format!("{status} · {skipped} önizleme kuyruğa alınamadı.");
        }
    }
    // Settle provenance in storage before notifying the view, including when
    // its window has closed or the provider was cancelled.
    if let Some((turn, mut info)) = turn_receipt {
        let completed = monocode_core::time::now_ms();
        info.duration_ms = info.started_at.map_or(0, |at| completed.saturating_sub(at));
        info.duration_known = true;
        info.completed_at = info.started_at.map(|_| completed);
        info.output_rate = worker_output_rate;
        info.stopped = cancelled;
        if let Err(error) = persistence::save_turn_receipt(&store, summary.id, turn, info) {
            status = format!("{status} · Saving turn metadata failed: {error}");
        }
    }
    if let Err(error) = handoff_save {
        status = format!("{status} · Saving handoff failed: {error}");
    }
    let final_swarm = (summary.provider == "antigravity")
        .then(|| {
            provider_id.as_deref().and_then(|id| {
                if cancelled {
                    let mut live_state =
                        monocode_core::tool::swarm::load_antigravity_swarm(id, true)?;
                    if saw_active_swarm || live_state.is_active() {
                        live_state.stop_all();
                        return Some(live_state);
                    }
                }
                monocode_core::tool::swarm::load_antigravity_swarm(id, false)
            })
        })
        .flatten();
    // Final status must still arrive after cancellation. Dropping a window closes
    // the receiver, so the worker never keeps a closed viewport alive.
    let _ = tx.send_blocking(Update {
        // A stop can make the UI skip intermediate updates. Keep the created
        // checkout in the final receipt so the next Send cannot create it twice.
        worktree_cwd: created_worktree,
        commands: None,
        provider_turn_id: None,
        turn_ready: false,
        follow_up_delivered: accepted_messages,
        follow_up_errors: Vec::new(),
        follow_up_deferred: Vec::new(),
        requeue: None,
        outbox_pending: None,
        delivered: initial_delivery,
        start,
        rows,
        provider_id,
        model: None,
        config_model: None,
        config_settings: None,
        config_effort: None,
        title: None,
        provider_title: None,
        context: None,
        metrics: None,
        output_rate: worker_output_rate,
        live_speed: None,
        usage_limit: if cancelled { None } else { usage_limit },
        background: None,
        swarm: final_swarm,
        approvals: Vec::new(),
        approvals_resolved: Vec::new(),
        questions: Vec::new(),
        questions_resolved: Vec::new(),
        handoff,
        detached: false,
        error_row: None,
        orchestration: None,
        status,
        finished: true,
    });
}

/// checkpointEdits.ts's sessionEditPaths: files named by successful edit tools.
/// The prompt a Mono chat's message was sent as, kept for as long as Hermes
/// keeps the child that sent it: the same message sent again after a failed
/// turn goes as the very same text. Hermes tells a retry of a prompt it may
/// already hold by its content, and the context and clock wrapped around
/// the message would make every resend new work, run a second time.
fn same_prompt_again(session: i64, asked: &str, wrapped: String) -> String {
    use std::sync::{Mutex, OnceLock};
    type Sent = std::collections::HashMap<i64, (std::time::Instant, String, String)>;
    static SENT: OnceLock<Mutex<Sent>> = OnceLock::new();
    const HELD: Duration = Duration::from_secs(180);
    let mut sent = SENT
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    sent.retain(|_, (at, _, _)| at.elapsed() < HELD);
    if let Some((_, before, prompt)) = sent.get(&session)
        && before == asked
    {
        return prompt.clone();
    }
    sent.insert(
        session,
        (std::time::Instant::now(), asked.to_owned(), wrapped.clone()),
    );
    wrapped
}

pub(crate) fn edited_paths(rows: &[Row]) -> Vec<String> {
    let mut paths = Vec::new();
    for row in rows.iter().filter(|r| r.role == "tool") {
        let Ok(tool) = serde_json::from_str::<monocode_core::tool::ToolCall>(&row.text) else {
            continue;
        };
        if tool.state != monocode_core::tool::ToolState::Completed {
            continue;
        }
        let shown = tool.presentation();
        if matches!(
            shown.action.as_str(),
            "Edit" | "Write" | "MultiEdit" | "NotebookEdit"
        ) {
            let input = serde_json::from_str::<serde_json::Value>(&tool.input).unwrap_or_default();
            let many = input["paths"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|path| path.as_str());
            let desktop = tool.display.as_ref().unwrap_or(&input["__desktop"]);
            let desktop_paths = desktop["paths"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|path| path.as_str());
            for path in shown
                .file_path
                .as_deref()
                .into_iter()
                .chain(many)
                .chain(desktop_paths)
            {
                if !path.is_empty() && !paths.iter().any(|p| p == path) {
                    paths.push(path.to_owned());
                }
            }
        }
    }
    paths
}

fn shlex_quote(text: &str) -> String {
    format!(
        "\"{}\"",
        text.replace('\\', "\\\\")
            .replace('\"', "\\\"")
            .replace('$', "\\$")
            .replace('`', "\\`")
    )
}

/// A thread that is not a lead yet can still hand work to agents when the
/// user asks, if this turn may change things and the thread has app access.
fn offers_delegation(settings: &monocode_core::agent::Settings, cwd: &str) -> bool {
    !cwd.starts_with("remote://") && may_delegate(settings)
}
/// A thread with app access that may change things can hand work to agents.
/// Remote turns reach the app through their host instead (`remote.rs`).
fn may_delegate(settings: &monocode_core::agent::Settings) -> bool {
    settings.mono.is_none()
        && !settings.master
        && !settings.text_only
        && !settings.plan
        && settings.access != monocode_core::agent::AccessMode::ReadOnly
        && settings
            .environment
            .contains_key(monocode_core::mono::bridge::SESSION_ENV)
}

#[cfg(test)]
mod delegation_tests {
    use super::offers_delegation;
    use monocode_core::agent::{AccessMode, Settings};

    #[test]
    fn only_local_threads_with_app_access_that_may_change_things_offer_delegation() {
        let thread = Settings {
            environment: [(
                monocode_core::mono::bridge::SESSION_ENV.to_owned(),
                "7".to_owned(),
            )]
            .into(),
            ..Default::default()
        };
        assert!(offers_delegation(&thread, "/repo"));
        // Agents and background jobs get no app credentials.
        assert!(!offers_delegation(&Settings::default(), "/repo"));
        assert!(!offers_delegation(&thread, "remote://host/repo"));
        let plan = Settings {
            plan: true,
            ..thread.clone()
        };
        assert!(!offers_delegation(&plan, "/repo"));
        let read_only = Settings {
            access: AccessMode::ReadOnly,
            ..thread.clone()
        };
        assert!(!offers_delegation(&read_only, "/repo"));
        let text = Settings {
            text_only: true,
            ..thread
        };
        assert!(!offers_delegation(&text, "/repo"));
    }
}

#[cfg(test)]
mod edited_paths_tests {
    use super::*;
    use monocode_core::tool::{ToolCall, ToolState};
    use serde_json::json;

    #[test]
    fn successful_edits_keep_real_paths_across_the_whole_session() {
        let row = |name: &str, state, input: serde_json::Value| {
            let mut tool = ToolCall::new("tool", name);
            tool.state = state;
            tool.input = input.to_string();
            Row {
                role: "tool".into(),
                text: serde_json::to_string(&tool).unwrap(),
                first: true,
                sent_at: None,
            }
        };
        let rows = vec![
            row(
                "Edit",
                ToolState::Completed,
                json!({"file_path":"/repo/a.rs", "cwd":"/repo"}),
            ),
            row(
                "Read",
                ToolState::Completed,
                json!({"file_path":"/repo/read.rs"}),
            ),
            row(
                "Write",
                ToolState::Failed,
                json!({"file_path":"/repo/failed.rs"}),
            ),
            row(
                "Edit",
                ToolState::Running,
                json!({"file_path":"/repo/running.rs"}),
            ),
            Row {
                role: "user".into(),
                text: "A plain question".into(),
                first: true,
                sent_at: None,
            },
            row(
                "fileChange",
                ToolState::Completed,
                json!({"path":"/repo/a.rs", "paths":["/repo/a.rs", "relative.rs"]}),
            ),
        ];
        assert_eq!(edited_paths(&rows), ["/repo/a.rs", "relative.rs"]);
    }
}

#[cfg(test)]
mod turn_speed_tests {
    use super::TurnSpeedTracker;
    use monocode_core::tool::{ToolCall, ToolState};
    use std::time::{Duration, Instant};

    #[test]
    fn worker_tracker_counts_text_reasoning_and_tool_inputs_while_pausing_sub_idle_tools() {
        let mut tracker = TurnSpeedTracker::default();
        let mut at = Instant::now();
        // 100 tok/s text stream (40 ASCII chars = 10 tokens every 100 ms).
        let chunk = "a".repeat(40);
        for _ in 0..6 {
            tracker.on_text(&chunk, at);
            at += Duration::from_millis(100);
        }
        // Stream growing tool input arguments at 100 tok/s too (40 ASCII chars = 10 tok).
        let mut tool = ToolCall::new("tool-1", "Edit");
        tool.input = "b".repeat(36); // "Edit" (1 tok) + 36 chars (9 tok) = 10 tok
        tracker.on_tool(&tool, at);
        at += Duration::from_millis(100);
        tool.input.push_str(&"b".repeat(40)); // +10 tok
        tracker.on_tool(&tool, at);

        // Tool executes for 700ms (< 1.5s IDLE) and completes with massive output.
        at += Duration::from_millis(700);
        tool.output = "x".repeat(50_000);
        tool.state = ToolState::Completed;
        tracker.on_tool(&tool, at);

        // Approval pause (600ms) followed by more writing at 100 tok/s.
        at += Duration::from_millis(600);
        tracker.pause();
        at += Duration::from_millis(100);
        for _ in 0..5 {
            tracker.on_text(&chunk, at);
            at += Duration::from_millis(100);
        }

        let rate = tracker.finish(at).expect("worker rate measured");
        assert!(
            (rate - 100.0).abs() < 1e-6,
            "sub-1.5s tool execution or output corrupted worker rate: got {rate}"
        );
    }

    #[test]
    fn worker_tracker_ignores_compaction_and_measures_fast_250ms_reply() {
        let mut tracker = TurnSpeedTracker::default();
        let t0 = Instant::now();
        let compaction = ToolCall::new("c1", "contextCompaction");
        tracker.on_tool(&compaction, t0);
        let t1 = t0 + Duration::from_secs(4);
        tracker.on_text(&"a".repeat(32), t1); // 8 tok
        let t2 = t1 + Duration::from_millis(250);
        tracker.on_text(&"a".repeat(48), t2); // +12 tok -> 12 / 0.25s = 48 tok/s
        let rate = tracker.finish(t2).expect("fast reply rate");
        assert!((rate - 48.0).abs() < 1e-6, "got {rate}");
    }

    #[test]
    fn worker_live_reading_streams_during_chunks_and_pauses_immediately_on_tool_run() {
        let mut tracker = TurnSpeedTracker::default();
        let t0 = Instant::now();

        // Single opening chunk has no rate yet.
        tracker.on_text(&"a".repeat(32), t0); // 8 tok
        assert_eq!(tracker.live_reading(), None);

        // Fast 300ms burst (+18 tok -> 60 tok/s) emits live Writing reading long before finish().
        let t1 = t0 + Duration::from_millis(150);
        tracker.on_text(&"a".repeat(36), t1); // +9 tok
        let t2 = t0 + Duration::from_millis(300);
        tracker.on_text(&"a".repeat(36), t2); // +9 tok -> 18 / 0.30s = 60 tok/s
        let snap = tracker
            .live_reading()
            .expect("live reading during 300ms streaming burst");
        assert!(
            snap.actively_writing,
            "must report actively writing during streaming"
        );
        assert!(!snap.tool_running);
        assert!((snap.reading - 60.0).abs() < 1e-6, "got {}", snap.reading);
        assert!((snap.average.unwrap() - 60.0).abs() < 1e-6);

        // Tool call starts executing with output (or completes in a single shot):
        // input tokens are credited BEFORE pausing, and live_reading immediately flips to Paused.
        let t3 = t2 + Duration::from_millis(100);
        let mut tool = ToolCall::new("tool-run-1", "Bash");
        tool.input = "b".repeat(20); // "Bash" (1 tok) + 20 chars (5 tok) = 6 tok over 0.1s = 60 tok/s
        tool.output = "running...".into();
        tool.state = ToolState::Running;
        tracker.on_tool(&tool, t3);
        let paused = tracker
            .live_reading()
            .expect("live reading stays visible while tool runs");
        assert!(
            !paused.actively_writing,
            "live_reading must immediately report paused when tool starts running"
        );
        assert!(paused.tool_running);
        assert!(
            (paused.reading - 60.0).abs() < 1e-6,
            "got {}",
            paused.reading
        );
        assert!((paused.average.unwrap() - 60.0).abs() < 1e-6);

        // Single-shot completed tool call right after a single opening chunk must ALSO
        // sample its input tokens before pausing instead of dropping the burst to None.
        let mut single_shot = TurnSpeedTracker::default();
        single_shot.on_text(&"a".repeat(32), t0); // 8 tok anchor
        let mut completed = ToolCall::new("tool-done-1", "Read");
        completed.input = "c".repeat(44); // "Read" (1 tok) + 44 chars (11 tok) = 12 tok over 0.25s = 48 tok/s
        completed.output = "file contents".into();
        completed.state = ToolState::Completed;
        single_shot.on_tool(&completed, t0 + Duration::from_millis(250));
        let shot = single_shot
            .live_reading()
            .expect("single-shot completed tool call must credit tokens before pausing");
        assert!(!shot.actively_writing);
        assert!(!shot.tool_running);
        assert!((shot.reading - 48.0).abs() < 1e-6, "got {}", shot.reading);
        assert!((shot.average.unwrap() - 48.0).abs() < 1e-6);

        // Running tool whose input stabilizes on the next update also flips immediately to Paused.
        let mut streaming_tool = TurnSpeedTracker::default();
        streaming_tool.on_text(&"a".repeat(32), t0); // 8 tok
        let mut edit = ToolCall::new("tool-edit-1", "Edit");
        edit.input = "d".repeat(56); // "Edit" (1 tok) + 56 chars (14 tok) = 15 tok over 0.25s = 60 tok/s
        streaming_tool.on_tool(&edit, t0 + Duration::from_millis(250));
        let edit_snap = streaming_tool.live_reading().unwrap();
        assert!(edit_snap.actively_writing);
        assert!(edit_snap.tool_running);
        assert!(
            (edit_snap.reading - 60.0).abs() < 1e-6,
            "got {}",
            edit_snap.reading
        );
        assert!((edit_snap.average.unwrap() - 60.0).abs() < 1e-6);
        // Same input on subsequent Running update -> input stabilized, tool is executing -> Paused.
        streaming_tool.on_tool(&edit, t0 + Duration::from_millis(400));
        let edit_paused = streaming_tool.live_reading().unwrap();
        assert!(!edit_paused.actively_writing);
        assert!(edit_paused.tool_running);
        assert!(
            (edit_paused.reading - 60.0).abs() < 1e-6,
            "got {}",
            edit_paused.reading
        );
        assert!((edit_paused.average.unwrap() - 60.0).abs() < 1e-6);
    }

    #[test]
    fn worker_snapshot_populates_distinct_reading_average_and_tracks_concurrent_tools() {
        let mut tracker = TurnSpeedTracker::default();
        let mut at = Instant::now();

        // Burst 1: 100 tok/s for 1.0s (100 written over 1.0s).
        for _ in 0..=10 {
            tracker.on_text(&"a".repeat(40), at); // 10 tok
            at += Duration::from_millis(100);
        }
        let burst1 = tracker.live_reading().unwrap();
        assert!(burst1.actively_writing);
        assert!(!burst1.tool_running);
        assert!((burst1.reading - 100.0).abs() < 1e-6);
        assert!((burst1.average.unwrap() - 100.0).abs() < 1e-6);

        // Two concurrent running tools keep tool_running true until both settle.
        let mut t1 = ToolCall::new("t1", "Bash");
        t1.input = "b".repeat(36);
        t1.output = "out1".into();
        t1.state = ToolState::Running;
        tracker.on_tool(&t1, at);
        assert!(tracker.live_reading().unwrap().tool_running);

        let mut t2 = ToolCall::new("t2", "Read");
        t2.input = "b".repeat(36);
        t2.output = "out2".into();
        t2.state = ToolState::Running;
        tracker.on_tool(&t2, at);
        assert!(tracker.live_reading().unwrap().tool_running);

        t1.state = ToolState::Completed;
        tracker.on_tool(&t1, at);
        assert!(
            tracker.live_reading().unwrap().tool_running,
            "second running tool must keep tool_running true"
        );
        t2.state = ToolState::Completed;
        tracker.on_tool(&t2, at);
        assert!(!tracker.live_reading().unwrap().tool_running);

        // Burst 2: faster 200 tok/s for 500ms -> sliding-window reading diverges from average.
        at += Duration::from_millis(200);
        for _ in 0..=5 {
            tracker.on_text(&"a".repeat(80), at); // 20 tok every 100ms = 200 tok/s
            at += Duration::from_millis(100);
        }
        let burst2 = tracker.live_reading().unwrap();
        assert!(burst2.actively_writing);
        assert!(!burst2.tool_running);
        assert!(
            (burst2.reading - 200.0).abs() < 1e-6,
            "got reading={}",
            burst2.reading
        );
        let avg = burst2.average.expect("turn average populated");
        assert!(
            avg < 160.0 && avg > 110.0,
            "cumulative average must reflect both 100 and 200 tok/s bursts, got {avg}"
        );
    }

    #[test]
    fn worker_tracker_late_tool_input_on_completion_does_not_leak_sub_idle_wait() {
        let mut tracker = TurnSpeedTracker::default();
        let t0 = Instant::now();

        // Burst 1: exact 100 tok/s over 500ms (50 written / 0.50s).
        for step in 0..=5 {
            tracker.on_text(&"a".repeat(40), t0 + Duration::from_millis(step * 100));
        }

        // Running tool arrives with empty input ("Bash" = 1 tok over 10ms = 100 tok/s).
        let t_tool_start = t0 + Duration::from_millis(510);
        let mut tool = ToolCall::new("late-tool-1", "Bash");
        tool.state = ToolState::Running;
        tracker.on_tool(&tool, t_tool_start);
        assert!(tracker.live_reading().unwrap().tool_running);

        // Tool executes for 800ms (< 1500ms IDLE) and completes with populated input.
        let t_tool_done = t_tool_start + Duration::from_millis(800);
        tool.input = "c".repeat(80); // +20 late tokens arriving only on completion
        tool.output = "command succeeded".into();
        tool.state = ToolState::Completed;
        tracker.on_tool(&tool, t_tool_done);

        let paused = tracker.live_reading().unwrap();
        assert!(!paused.actively_writing);
        assert!(!paused.tool_running);
        assert!(
            (paused.average.unwrap() - 100.0).abs() < 1e-6,
            "800ms tool execution wait leaked on late input completion: got {:?}",
            paused.average
        );

        // Also verify a previously-seen running tool receiving output + late input while still
        // Running after 700ms (< IDLE) does not leak that wait either.
        let t_burst2 = t_tool_done + Duration::from_millis(100);
        for step in 0..=5 {
            tracker.on_text(
                &"a".repeat(40),
                t_burst2 + Duration::from_millis(step * 100),
            );
        }
        let t_tool2_start = t_burst2 + Duration::from_millis(510);
        let mut tool2 = ToolCall::new("late-tool-2", "Bash");
        tool2.state = ToolState::Running;
        tracker.on_tool(&tool2, t_tool2_start);
        tool2.input = "d".repeat(60);
        tool2.output = "streaming stdout".into();
        tracker.on_tool(&tool2, t_tool2_start + Duration::from_millis(700));
        let paused2 = tracker.live_reading().unwrap();
        assert!(!paused2.actively_writing);
        assert!(paused2.tool_running);
        assert!(
            (paused2.average.unwrap() - 100.0).abs() < 1e-6,
            "700ms wait leaked on running output+late input: got {:?}",
            paused2.average
        );

        let final_rate = tracker
            .finish(t_tool2_start + Duration::from_millis(750))
            .expect("final rate measured");
        assert!(
            (final_rate - 100.0).abs() < 1e-6,
            "sub-IDLE wait leaked into final worker rate: got {final_rate}"
        );
    }
}
