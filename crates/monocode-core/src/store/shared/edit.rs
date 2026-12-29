use super::*;
use crate::store::EditSnapshot;

impl Store {
    pub(in crate::store) fn shared_validate_edit_rows(
        &self,
        id: i64,
        expected: &[Value],
        rows: &[Row],
    ) -> Result<(), String> {
        let current = self.shared_blocks(id)?;
        if current != expected || blocks::project(&current)? != rows {
            return Err("Conversation metadata changed; its history was preserved".into());
        }
        Ok(())
    }
    pub(in crate::store) fn shared_edit_queue_empty(&self, id: i64) -> Result<(), String> {
        // Validation must not refresh the optimistic queue/history revision:
        // a failed edit leaves the visible revision old and still guarded.
        let field = self.shared_field("queued_messages_json", "'[]'");
        let raw: String = sql(self.conn.query_row(
            &format!("SELECT {field} FROM sessions WHERE id=?1"),
            [self.persisted_session_id(id)?],
            |row| row.get(0),
        ))?;
        let queued: Vec<Value> = parse(&raw)?;
        if !queued.is_empty()
            || self
                .shared_blocks(id)?
                .iter()
                .any(|block| block["draft"] == true)
        {
            return Err(
                "Clear queued messages and saved drafts before editing the last message".into(),
            );
        }
        Ok(())
    }
    pub(in crate::store) fn shared_prepare_edit(
        &self,
        id: i64,
        expected: &[Row],
        turn_id: Option<&str>,
    ) -> Result<EditSnapshot, String> {
        self.shared_writable()?;
        self.edit_queue_empty(id)?;
        let session = self
            .sessions()?
            .into_iter()
            .find(|s| s.id == id)
            .ok_or("Conversation no longer exists")?;
        if !crate::provider::supports_rewind(crate::provider::Kind::from_id(&session.provider)) {
            return Err("This provider does not support editing the last turn".into());
        }
        let blocks = self.shared_blocks(id)?;
        if self
            .shared_all_blocks(id)?
            .iter()
            .any(|b| b["role"] == "handoff")
        {
            return Err("Editing a turn across a provider handoff is unavailable".into());
        }
        let rows = blocks::project(&blocks)?;
        if rows != expected {
            return Err("Conversation changed; reopen it before editing".into());
        }
        let latest = blocks
            .iter()
            .rposition(|b| b["role"] == "user" && b["internal"] != true && b["draft"] != true)
            .ok_or("No user message to edit")?;
        let block = &blocks[latest];
        if ["secondOpinion", "noteCard", "ciContext"]
            .iter()
            .any(|field| !block[*field].is_null())
        {
            return Err("This contextual user message cannot be edited".into());
        }
        let provider_turn_id = block["providerTurnId"]
            .as_str()
            .or(turn_id)
            .filter(|id| !id.trim().is_empty())
            .map(str::to_owned);
        let settings = self.agent_settings(id)?.unwrap_or_default();
        let mut first = latest;
        if session.provider == "codex" {
            let exact = provider_turn_id
                .as_deref()
                .ok_or("Codex did not expose an exact user turn to edit")?;
            for index in (0..latest).rev() {
                let prior = &blocks[index];
                if prior["role"] == "user" {
                    if prior["providerTurnId"].as_str() != Some(exact) {
                        break;
                    }
                    if prior["internal"] != true && prior["draft"] != true {
                        first = index;
                    }
                }
            }
            if block["providerTurnId"].is_null() {
                if let Some(row_start) =
                    super::super::edit::codex_turn_start(&rows, &settings, exact)
                {
                    let mut offset = 0;
                    for (index, candidate) in blocks.iter().enumerate().take(latest + 1) {
                        if offset == row_start
                            && candidate["role"] == "user"
                            && candidate["internal"] != true
                        {
                            first = index;
                            break;
                        }
                        offset += blocks::project(std::slice::from_ref(candidate))?.len();
                    }
                } else if blocks
                    .iter()
                    .filter(|block| {
                        block["role"] == "user"
                            && block["internal"] != true
                            && block["draft"] != true
                    })
                    .count()
                    > 1
                {
                    return Err(
                        "Codex user-turn boundaries are unavailable; history was preserved".into(),
                    );
                }
            }
        }
        let start = blocks::project(&blocks[..first])?.len();
        let mut prompt = block["text"].as_str().unwrap_or("").to_owned();
        if block["monocode"] == true {
            prompt = format!("/operator {prompt}");
        }
        let attachments = block["attachments"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|a| {
                a["path"]
                    .as_str()
                    .map(PathBuf::from)
                    .ok_or("An original attachment cannot be restored safely".to_owned())
            })
            .collect::<Result<Vec<_>, _>>()?;
        if attachments.is_empty() && super::super::edit::untracked_attachment_tail(&prompt) {
            return Err("This message has attachment links without a saved attachment manifest and cannot be edited safely".into());
        }
        if prompt.trim().is_empty() && attachments.is_empty() {
            return Err("No editable prompt text or attachments".into());
        }
        Ok(EditSnapshot {
            start,
            prompt,
            attachments,
            provider_turn_id,
            provider_id: session.provider_id.ok_or("No provider session to edit")?,
            account_id: settings.account.id,
            cwd: settings.worktree_cwd.unwrap_or(session.cwd),
            rows,
            blocks: Some(blocks),
            block_start: first,
            provider: session.provider,
        })
    }
    pub(in crate::store) fn shared_finish_edit(
        &self,
        id: i64,
        edit: &EditSnapshot,
        provider_id: &str,
    ) -> Result<(), String> {
        self.shared_writable()?;
        let tx = sql(self.conn.unchecked_transaction())?;
        self.validate_edit_last_turn(id, edit)?;
        let blocks = edit
            .blocks
            .as_ref()
            .ok_or("Missing source revision for edit")?;
        let next = &blocks[..edit.block_start];
        self.shared_store_blocks(id, next)?;
        self.shared_patch(
            id,
            &[
                ("provider_session_id", json!(provider_id)),
                ("updated_at", json!(crate::time::now_ms())),
                (
                    "has_user_message",
                    json!(next.iter().any(|b| b["role"] == "user"
                        && b["internal"] != true
                        && b["draft"] != true)),
                ),
            ],
        )?;
        if let Some(mut settings) = self.agent_settings(id)? {
            settings.turns.retain(|&row, _| row < edit.start);
            // The validated prefix already retains its original rich turn
            // receipts. Save only the trimmed sidecar/preferences in this tx.
            self.shared_save_agent_preferences(id, &settings)?;
        }
        self.save_context_usage(id, &Default::default())?;
        sql(tx.commit())?;
        self.shared
            .as_ref()
            .unwrap()
            .snapshots
            .borrow_mut()
            .insert(id, HistoryRevision::of(next));
        // The turn is gone only after the transaction commits. A filesystem
        // error must not turn a successful provider rewind into a failed edit.
        if let (Ok(Some(archive)), Some((kept, removed))) = (
            self.visual_archive(id),
            edit.rows.split_at_checked(edit.start),
        ) {
            let stamp = |r: &Row| match r.role.as_str() {
                "user" | "assistant" | "visual" if r.first => r.sent_at.filter(|&at| at != 0),
                _ => None,
            };
            if let Err(error) = archive.discard(
                kept.iter().filter_map(stamp),
                removed.iter().filter_map(stamp),
            ) {
                eprintln!("Could not remove discarded conversation previews: {error}");
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(blocks: Value) -> (Store, i64) {
        let store = Store::open_monocode(Path::new(":memory:")).unwrap();
        let session = store.create("codex", "/project").unwrap();
        store.provider_id(session.id, "thread").unwrap();
        store
            .shared_store_blocks(session.id, blocks.as_array().unwrap())
            .unwrap();
        (store, session.id)
    }
    #[test]
    fn confirmed_rewind_removes_only_the_discarded_turns_previews() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open_monocode(&dir.path().join("edit.db")).unwrap();
        let id = store.create("codex", "/project").unwrap().id;
        store.provider_id(id, "thread").unwrap();
        let blocks = json!([
            {"id":"a","role":"user","text":"Earlier","providerTurnId":"first","sentAt":100},
            {"id":"b","role":"assistant","text":"Kept","sentAt":101},
            {"id":"c","role":"user","text":"Last","providerTurnId":"second","sentAt":200},
            {"id":"d","role":"assistant","text":"Replaced","sentAt":201}
        ]);
        store
            .shared_store_blocks(id, blocks.as_array().unwrap())
            .unwrap();
        let archive = store.visual_archive(id).unwrap().unwrap();
        let key = ["photo.png"];
        archive.row(101).save(&key, b"earlier").unwrap();
        archive.photo(200).save(&key, b"photo").unwrap();
        let pending = archive.row(201);
        pending.save(&key, b"last").unwrap();
        let rows = store.load(id).unwrap().rows;
        let edit = store.prepare_edit_last_turn(id, &rows, None).unwrap();
        assert_eq!(pending.read(&key).unwrap().unwrap(), b"last");
        store.finish_edit_last_turn(id, &edit, "thread").unwrap();
        assert!(pending.save(&["other"], b"late").is_err());
        drop(pending);
        drop(archive);
        let reopened = store.visual_archive(id).unwrap().unwrap();
        assert_eq!(reopened.row(101).read(&key).unwrap().unwrap(), b"earlier");
        assert_eq!(reopened.photo(200).read(&key).unwrap(), None);
        assert_eq!(reopened.row(201).read(&key).unwrap(), None);
    }

    #[test]
    fn rich_prefix_and_hidden_metadata_survive_grouped_codex_turn_replacement() {
        let blocks = json!([
            {"id":"initial","role":"user","text":"Earlier","providerTurnId":"old","future":{"keep":true},
             "startedAt":100,"durationMs":5000,"turnModel":{"harness":"codex","id":"codex:old-model","name":"Earlier Model"}},
            {"id":"answer","role":"assistant","text":"Kept","citations":["source"]},
            {"id":"hidden","role":"system","internal":true,"text":"Prior metadata","future":7},
            {"id":"original","role":"user","text":"Original turn","providerTurnId":"turn"},
            {"id":"work","role":"assistant","text":"Working"},
            {"id":"steer","role":"user","text":"Edited follow-up","providerTurnId":"turn","attachments":[{"id":"image","path":"/tmp/image.png","future":true}]},
            {"id":"replaced","role":"assistant","text":"Old answer"}
        ]);
        let (mut store, id) = fixture(blocks.clone());
        let rows = store.load(id).unwrap().rows;
        let edit = store.prepare_edit_last_turn(id, &rows, None).unwrap();
        assert_eq!(edit.start, 2);
        assert_eq!(edit.prompt, "Edited follow-up");
        assert_eq!(edit.attachments, vec![PathBuf::from("/tmp/image.png")]);
        assert_eq!(
            store.shared_blocks(id).unwrap(),
            blocks.as_array().unwrap().to_vec()
        );
        store.finish_edit_last_turn(id, &edit, "thread").unwrap();
        assert_eq!(
            store.shared_blocks(id).unwrap(),
            blocks.as_array().unwrap()[..3]
        );
        assert_eq!(store.load(id).unwrap().rows, rows[..2]);
        let retained = store.agent_settings(id).unwrap().unwrap();
        assert_eq!(retained.turns.len(), 1);
        assert_eq!(retained.turns[&1].model, "Earlier Model");
        assert_eq!(retained.turns[&1].duration_ms, 5000);
    }
    #[test]
    fn hidden_metadata_changes_during_provider_rewind_preserve_every_source_block() {
        let (mut store, id) = fixture(json!([
            {"id":"user","role":"user","text":"Prompt","providerTurnId":"turn"},
            {"id":"answer","role":"assistant","text":"Answer","future":"first"}
        ]));
        let rows = store.load(id).unwrap().rows;
        let edit = store.prepare_edit_last_turn(id, &rows, None).unwrap();
        let mut newer = store.shared_blocks(id).unwrap();
        newer[1]["future"] = json!("another window");
        store.shared_store_blocks(id, &newer).unwrap();
        assert!(store.finish_edit_last_turn(id, &edit, "fork").is_err());
        assert_eq!(store.shared_blocks(id).unwrap(), newer);
        assert_eq!(
            store.sessions().unwrap()[0].provider_id.as_deref(),
            Some("thread")
        );
    }
    #[test]
    fn saved_drafts_queues_handoffs_and_missing_provider_ids_do_not_allow_rewind() {
        for blocks in [
            json!([{"role":"user","id":"u","text":"Prompt"}]),
            json!([{"role":"handoff","id":"h","text":"Handoff"},{"role":"user","id":"u","text":"Prompt","providerTurnId":"turn"}]),
            json!([{"role":"user","id":"u","text":"Prompt","providerTurnId":"turn"},{"role":"user","id":"draft","draft":true,"text":"Saved"}]),
            json!([{"role":"user","id":"u","text":"Prompt","providerTurnId":"turn","noteCard":{"title":"Context"}}]),
        ] {
            let (store, id) = fixture(blocks.clone());
            let rows = store.load(id).unwrap().rows;
            assert!(store.prepare_edit_last_turn(id, &rows, None).is_err());
            assert_eq!(
                store.shared_blocks(id).unwrap(),
                blocks.as_array().unwrap().to_vec()
            );
        }
    }
    #[test]
    fn a_queue_added_after_preparation_is_never_removed_by_confirmed_rewind() {
        let (mut store, id) =
            fixture(json!([{"role":"user","id":"u","text":"Prompt","providerTurnId":"turn"}]));
        let rows = store.load(id).unwrap().rows;
        let edit = store.prepare_edit_last_turn(id, &rows, None).unwrap();
        let queue = crate::follow_up::State {
            revision: 1,
            messages: vec![crate::follow_up::Message {
                id: "queued".into(),
                text: "New queued prompt".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        store.save_follow_ups(id, &queue).unwrap();
        assert!(store.finish_edit_last_turn(id, &edit, "fork").is_err());
        assert_eq!(store.load(id).unwrap().rows, rows);
        assert_eq!(
            store.follow_ups(id).unwrap().messages[0].text,
            "New queued prompt"
        );
    }
    #[test]
    fn confirmed_rewind_drops_removed_turn_output_rate_without_leaking_to_replacement() {
        let blocks = json!([
            {"id":"u1","role":"user","text":"First","providerTurnId":"t1","startedAt":100,"durationMs":2000,"outputRate":42.5},
            {"id":"a1","role":"assistant","text":"Answer 1"},
            {"id":"u2","role":"user","text":"Second","providerTurnId":"t2","startedAt":5000,"durationMs":3000,"outputRate":99.0},
            {"id":"a2","role":"assistant","text":"Answer 2"}
        ]);
        let (mut store, id) = fixture(blocks);
        let rows = store.load(id).unwrap().rows;
        let initial = store.agent_settings(id).unwrap().unwrap();
        assert_eq!(initial.turns[&1].output_rate, Some(42.5));
        assert_eq!(initial.turns[&3].output_rate, Some(99.0));
        // Persist sidecar so it also contains turn 3's output_rate before rewind.
        store.save_agent_settings(id, &initial).unwrap();

        let edit = store.prepare_edit_last_turn(id, &rows, None).unwrap();
        store.finish_edit_last_turn(id, &edit, "thread").unwrap();

        let after_rewind = store.agent_settings(id).unwrap().unwrap();
        assert_eq!(after_rewind.turns.len(), 1);
        assert_eq!(after_rewind.turns[&1].output_rate, Some(42.5));
        assert!(!after_rewind.turns.contains_key(&3));

        // Appending a brand-new replacement turn at row offset 3 must not inherit 99.0.
        let mut next = store.shared_blocks(id).unwrap();
        next.push(json!({"id":"u2-new","role":"user","text":"Replacement","providerTurnId":"t3","startedAt":9000,"durationMs":1500}));
        next.push(json!({"id":"a2-new","role":"assistant","text":"Fresh answer"}));
        store.shared_store_blocks(id, &next).unwrap();
        let replaced = store.agent_settings(id).unwrap().unwrap();
        assert_eq!(replaced.turns[&1].output_rate, Some(42.5));
        assert_eq!(replaced.turns[&3].output_rate, None);
    }
}
