//! AUTO offers travel with the scheduled job, not the fixed leaf attempt. Only
//! the graph driver can move a successful result into the group's Acceptance.
use super::*;
use crate::dynamic::DynamicNodeKind;

#[derive(Default)]
pub(crate) struct AutoJob {
    offer: Option<Arc<BranchOffer>>,
    inputs: Vec<Arc<Accepted>>,
}

pub(super) struct BranchOffer {
    pub(super) branch: AutoBranch,
    pub(super) staged: Mutex<Option<Arc<Staged>>>,
    // Each actual hidden submission (including reminders/retries) has its own
    // operation. A matching logical prompt ID alone does not attest this offer.
    owner: Mutex<Option<(AcpLifecycleOwner, bool)>>,
}

impl BranchOffer {
    pub(super) fn record(&self, owner: &AcpLifecycleOwner, hidden: bool) -> Option<()> {
        *self.owner.lock().ok()? = Some((owner.clone(), hidden));
        Some(())
    }

    pub(super) fn check_owner(
        &self,
        prompt: &AcpPromptRetryState,
        header: &AcpLifecycleHeader,
        activity: AcpLiveTurnActivity,
    ) -> Result<()> {
        let owner = self.owner.lock().map_err(|_| StoreError::Unavailable)?;
        let (owner, hidden) = owner.as_ref().ok_or(StoreError::InvalidSource)?;
        ensure!(
            prompt.hidden_from_chat == *hidden,
            StoreError::InvalidSource
        );
        check_acp_owner(owner, header, activity)
    }
}

struct Accepted {
    offer: Arc<BranchOffer>,
    staged: Arc<Staged>,
    proposal_id: String,
}

/// Scoped to one graph driver. Failures, interrupted recovery and stale messages
/// never contribute; dropping the driver releases all unconsumed snapshots.
#[derive(Default)]
pub(crate) struct AutoMaterials(Vec<Arc<Accepted>>);

impl AutoMaterials {
    pub(crate) fn accept(
        &mut self,
        graph: &DynamicGraphState,
        job: &AutoJob,
        execution_id: Option<&str>,
    ) {
        let Some(offer) = &job.offer else { return };
        if execution_id != Some(offer.branch.execution_id.as_str()) {
            return;
        }
        let Some(staged) = offer.staged.lock().ok().and_then(|slot| slot.clone()) else {
            return;
        };
        if staged.frozen.get().is_some()
            && let Some(id) = offer.branch.accepted_end(&staged.source, graph)
        {
            self.0.push(Arc::new(Accepted {
                offer: Arc::clone(offer),
                staged,
                proposal_id: id.to_owned(),
            }));
        }
    }

    pub(crate) fn launch(&mut self, graph: &DynamicGraphState, node: &DynamicNodeState) -> AutoJob {
        let mut job = AutoJob::default();
        if self.0.is_empty() {
            return job;
        }
        if node.kind == DynamicNodeKind::Acceptance
            && crate::app::dynamic_end_summary_is_outer_handoff(graph, node)
        {
            job.inputs = std::mem::take(&mut self.0);
        } else if node.kind == DynamicNodeKind::Worker && node.group_id.is_some() {
            self.0
                .retain(|input| input.staged.source.locator.node_id != node.id);
        }
        job
    }
}

impl AutoJob {
    pub(crate) fn has_offer(&self) -> bool {
        self.offer.is_some()
    }

    pub(super) fn control(&self, l: &PromptFileAttemptLocator) -> Option<Arc<BranchOffer>> {
        let offer = self.offer.as_ref()?;
        let slot = offer.staged.lock().ok()?;
        let staged = slot.as_ref()?;
        (&staged.source.locator == l && staged.frozen.get().is_some()).then(|| Arc::clone(offer))
    }

    pub(super) fn handle(
        &mut self,
        binding: &Arc<Binding>,
        locator: &PromptFileAttemptLocator,
        context: &PromptRuntimeContext,
        graph: &DynamicGraphState,
        node: &DynamicNodeState,
        profile: Option<&str>,
    ) -> Result<Option<DeliveryHandle>> {
        // A new business invocation, even one losing its marker or failing to
        // allocate, revokes the previous offer. Hidden controls never enter here.
        self.offer = None;
        let access = if outer_candidate(locator, graph, node) {
            DeliveryAccess::Author {
                slot: Default::default(),
                materials: Vec::new(),
                auto: Some(AutoAuthor {
                    execution_id: node.runtime_execution_id.clone(),
                    inputs: self.inputs.clone(),
                }),
            }
        } else if let Some(branch) = AutoBranch::declared(locator, graph, node, profile) {
            let offer = Arc::new(BranchOffer {
                branch,
                staged: Mutex::new(None),
                owner: Mutex::new(None),
            });
            self.offer = Some(Arc::clone(&offer));
            DeliveryAccess::Materials {
                slot: Default::default(),
                branch: Some(offer),
            }
        } else {
            return Ok(None);
        };
        let Some(mut handle) = binding.handle(locator, context)? else {
            return Ok(None);
        };
        handle.access = access;
        Ok(Some(handle))
    }
}

#[derive(Clone)]
pub(super) struct AutoAuthor {
    execution_id: Option<String>,
    inputs: Vec<Arc<Accepted>>,
}

impl AutoAuthor {
    pub(super) fn source(
        &self,
        binding: &Binding,
        call: &DeliveryInvocation<'_>,
        graph: &DynamicGraphState,
    ) -> Result<(DeliverySource, Vec<Arc<FrozenMaterials>>)> {
        let source = DeliverySource::auto(call, graph).ok_or(StoreError::InvalidSource)?;
        let mut materials = Vec::new();
        ensure!(
            self.execution_id.is_some()
                && graph
                    .nodes
                    .iter()
                    .find(|node| node.id == call.locator.node_id)
                    .is_some_and(|node| node.runtime_execution_id == self.execution_id),
            StoreError::InvalidSource
        );
        for input in &self.inputs {
            let business = &input.staged.source;
            if business.run_uuid != source.run_uuid
                || !input
                    .offer
                    .branch
                    .feeds(business, &input.proposal_id, call.locator, graph)
            {
                continue;
            }
            let dir = binding.attempt_dir(&business.locator);
            let current = with_prompt_snapshot(&snapshot(&dir), |prompt, header| {
                input
                    .offer
                    .check_owner(&prompt, &header, AcpLiveTurnActivity::Idle)?;
                ensure!(
                    business.matches_material_turn(&prompt, &header),
                    StoreError::InvalidSource
                );
                Ok(())
            });
            if current.is_ok()
                && ensure_no_pending(&dir).is_ok()
                && let Some(set) = input.staged.frozen.get()
            {
                materials.push(Arc::clone(set));
            }
        }
        Ok((source, materials))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        domain::{PauseReason, VERSION},
        dynamic::DynamicNodeStatus,
        multica_delivery::local::DirectFixture,
        storage::write_json,
    };
    use serde_json::json;

    fn fixture() -> (
        tempfile::TempDir,
        DirectFixture,
        DynamicGraphState,
        DeliveryHandle,
    ) {
        let (temp, paths, task, f, graph) = DirectFixture::auto_branch_setup();
        let locator = f.source.locator.clone();
        write_json(
            &paths.task_file(&locator.task_id),
            &json!({"version":VERSION,"id":locator.task_id,"uuid":locator.task_uuid}),
        )
        .unwrap();
        write_json(&paths.run_file(&locator.task_id, &locator.run_id), &f.run).unwrap();
        let binding = Arc::new(Binding {
            store: DeliveryStore::open(&paths).unwrap(),
            paths,
            initial_locator: locator.clone(),
            follow_up: None,
            mode: ConversationRunMode::Auto,
            task: task.clone(),
            output_schema: None,
            current_claim: Box::new(move |_| Some(task.clone())),
            staged: Default::default(),
            candidate: Mutex::new(Candidate {
                version: DeliveryVersion::unedited(0),
                frozen: None,
                control: None,
            }),
        });
        let branch = AutoBranch::declared(&locator, &graph, &graph.nodes[0], None).unwrap();
        let owner = AcpLifecycleOwner {
            turn_id: f.source.prompt_id.clone(),
            operation_id: "operation".into(),
            revision: 1,
        };
        let offer = Arc::new(BranchOffer {
            branch,
            staged: Default::default(),
            owner: Mutex::new(Some((owner, false))),
        });
        let handle = DeliveryHandle {
            binding,
            locator,
            access: DeliveryAccess::Materials {
                slot: Default::default(),
                branch: Some(offer),
            },
        };
        (temp, f, graph, handle)
    }

    fn write_prompt(handle: &DeliveryHandle, f: &DirectFixture, completed: bool) {
        let dir = handle.binding.attempt_dir(&handle.locator);
        write_json(&snapshot(&dir), &json!({
            "turnId":f.source.prompt_id, "lifecycleOperationId":"operation", "promptEventId":f.source.prompt_event_id,
            "acpRevision":if completed {2} else {1}, "promptRetry":f.auto_invocation().prompt,
            "latestTurnStatus":if completed {"completed"} else {"none"},
            "liveTurnActivity":if completed {"idle"} else {"running"}
        })).unwrap();
    }

    fn graph_path(handle: &DeliveryHandle) -> Utf8PathBuf {
        let l = &handle.locator;
        handle.binding.paths.dynamic_graph_file(
            &l.task_id,
            &l.run_id,
            &l.round_id,
            l.outer_node_id.as_ref().unwrap(),
            l.outer_attempt_id.as_ref().unwrap(),
        )
    }

    #[test]
    fn auto_branch_full_directory_budget_omits_only_the_offer() {
        let (_temp, f, graph, handle) = fixture();
        write_json(&graph_path(&handle), &graph).unwrap();
        write_prompt(&handle, &f, false);
        let binding = &handle.binding;
        let other = DeliveryStore::open(&binding.paths).unwrap();
        let mut turns: Vec<_> = (0..128)
            .map(|_| other.begin_materials(&binding.task).unwrap())
            .collect();
        let DeliveryAccess::Materials { slot, .. } = &handle.access else {
            unreachable!()
        };
        let dir = binding.attempt_dir(&handle.locator);
        let prepare = || handle.prepare(&dir, f.auto_invocation().prompt, DesktopLanguage::En);
        assert!(prepare().unwrap().is_none());
        assert!(slot.lock().unwrap().is_none());

        // Omitting the offer must not bypass send admission for a closed turn.
        write_prompt(&handle, &f, true);
        assert!(matches!(
            prepare().unwrap_err().downcast_ref::<StoreError>(),
            Some(StoreError::InvalidSource)
        ));

        write_prompt(&handle, &f, false);
        drop(turns.pop().unwrap());
        assert!(prepare().unwrap().is_some());
        assert!(slot.lock().unwrap().is_some());
    }

    fn delivery_db(handle: &DeliveryHandle) -> (Utf8PathBuf, rusqlite::Connection) {
        let root = handle
            .binding
            .paths
            .user_gold_band_dir()
            .join("multica-delivery");
        let conn = rusqlite::Connection::open_with_flags(
            root.join("delivery.db").as_std_path(),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE,
        )
        .unwrap();
        (root, conn)
    }

    #[test]
    fn auto_branch_rejected_send_releases_materials_after_session_unlock() {
        use crate::acp::events::{BEFORE_PROMPT_SNAPSHOT, BEFORE_PROMPT_SNAPSHOT_UNLOCK};

        let (_temp, f, graph, handle) = fixture();
        write_json(&graph_path(&handle), &graph).unwrap();
        write_prompt(&handle, &f, false);
        let (root, conn) = delivery_db(&handle);
        let prompt = f.auto_invocation().prompt;
        let next_retry = prompt.retry_attempt + 1;
        let observed = std::rc::Rc::new(std::cell::Cell::new(None));
        let at_unlock = observed.clone();
        BEFORE_PROMPT_SNAPSHOT.set(Some(Box::new(move |path| {
            let id: String = conn
                .query_row(
                    "SELECT id FROM delivery_resources WHERE kind = 'turn'",
                    [],
                    |row| row.get(0),
                )
                .unwrap();
            let turn = root.join(format!("turn-{id}"));
            assert!(turn.is_dir());
            let mut snapshot: serde_json::Value = read_json(path).unwrap();
            snapshot["promptRetry"]["retryAttempt"] = json!(next_retry);
            write_json(path, &snapshot).unwrap();

            // Record under the real session guard; assert outside it to avoid poisoning the stripe.
            BEFORE_PROMPT_SNAPSHOT_UNLOCK.set(Some(Box::new(move |_| {
                at_unlock.set(Some((turn.is_dir(), turn)));
            })));
        })));

        let dir = handle.binding.attempt_dir(&handle.locator);
        let error = handle
            .prepare(&dir, prompt, DesktopLanguage::En)
            .unwrap_err();
        assert!(matches!(
            error.downcast_ref::<StoreError>(),
            Some(StoreError::InvalidSource)
        ));
        let (still_present, turn) = observed.take().expect("send admission was not observed");
        assert!(
            still_present,
            "materials removed under the ACP session lock"
        );
        assert!(
            !turn.try_exists().unwrap(),
            "rejected turn was not released"
        );
    }

    #[test]
    fn auto_branch_registration_failure_rejects_send() {
        let (_temp, f, graph, handle) = fixture();
        write_json(&graph_path(&handle), &graph).unwrap();
        write_prompt(&handle, &f, false);
        let (_, conn) = delivery_db(&handle);
        conn.execute_batch(
            "CREATE TRIGGER reject_turn BEFORE INSERT ON delivery_resources
             WHEN NEW.kind = 'turn'
             BEGIN SELECT RAISE(ABORT, 'registration failed'); END;",
        )
        .unwrap();

        let dir = handle.binding.attempt_dir(&handle.locator);
        let error = handle
            .prepare(&dir, f.auto_invocation().prompt, DesktopLanguage::En)
            .unwrap_err();
        assert!(matches!(
            error.downcast_ref::<StoreError>(),
            Some(StoreError::Sqlite(e)) if e.sqlite_error_code() == Some(rusqlite::ErrorCode::ConstraintViolation)
        ));
        let DeliveryAccess::Materials { slot, .. } = &handle.access else {
            unreachable!()
        };
        assert!(slot.lock().unwrap().is_none());
    }

    #[test]
    fn auto_branch_late_freeze_does_not_reserve_materials_budget() {
        for state in ["current", "paused", "replaced"] {
            let (_temp, f, mut graph, mut handle) = fixture();
            let binding = Arc::clone(&handle.binding);
            let l = &handle.locator;
            let path = graph_path(&handle);
            write_json(&path, &graph).unwrap();
            write_prompt(&handle, &f, false);
            handle
                .prepare(
                    &binding.attempt_dir(l),
                    f.auto_invocation().prompt,
                    DesktopLanguage::En,
                )
                .unwrap()
                .unwrap();
            let DeliveryAccess::Materials {
                slot,
                branch: Some(offer),
            } = &handle.access
            else {
                unreachable!()
            };
            slot.lock().unwrap().as_ref().unwrap().fill_test_budget();
            let offer = Arc::clone(offer);
            write_prompt(&handle, &f, true);
            let node = &mut graph.nodes[0];
            if state == "paused" {
                node.status = DynamicNodeStatus::Paused;
                node.pause_reason = Some(PauseReason::ProcessInterrupted);
                node.pause_runtime_execution("2");
            } else if state == "replaced" {
                node.begin_runtime_execution("new-job", "2");
            }
            write_json(&path, &graph).unwrap();
            binding.graph(l).unwrap();
            handle.provider_finished(true);
            // Keep the job alive: a stale freeze must not block another full manifest.
            let next = binding.store.begin_materials(&binding.task).unwrap();
            next.fill_test_budget();
            let result = binding.store.freeze_materials(next);
            assert_eq!(
                result.is_ok(),
                state != "current",
                "{state}: {:?}",
                result.err()
            );
            assert_eq!(
                offer
                    .staged
                    .lock()
                    .unwrap()
                    .as_ref()
                    .unwrap()
                    .frozen
                    .get()
                    .is_some(),
                state == "current"
            );
        }
    }

    #[test]
    fn auto_author_without_inputs_rejects_a_replaced_execution() {
        let (_temp, f, mut graph, handle) = fixture();
        graph.nodes[0].group_id = None;
        let author = AutoAuthor {
            execution_id: graph.nodes[0].runtime_execution_id.clone(),
            inputs: vec![],
        };
        let source =
            |graph: &DynamicGraphState| author.source(&handle.binding, &f.auto_invocation(), graph);
        assert!(source(&graph).is_ok());
        graph.nodes[0].begin_runtime_execution("replacement", "2");
        assert!(source(&graph).is_err());
    }

    #[test]
    fn auto_branch_send_rechecks_outer_workspace_phase_only_for_materials() {
        let (_temp, f, _graph, mut handle) = fixture();
        write_prompt(&handle, &f, false);
        let dir = handle.binding.attempt_dir(&handle.locator);
        let path = handle.binding.paths.run_file(&f.run.task_id, &f.run.id);
        let send = |handle: &DeliveryHandle, initial: &RunState, live: &RunState| {
            write_json(&path, live).unwrap();
            handle
                .with_admitted_send(&dir, f.auto_invocation().prompt, initial, || Ok(()))
                .is_ok()
        };
        let mut preparing = f.run.clone();
        preparing.execution.phase = RuntimeExecutionPhase::PreparingWorkspace;
        assert!(send(&handle, &f.run, &f.run));
        assert!(send(&handle, &f.run, &preparing));
        assert!(send(&handle, &preparing, &f.run));
        let mut paused = f.run.clone();
        paused.status = RunStatus::Paused;
        paused.execution.phase = RuntimeExecutionPhase::Paused;
        assert!(!send(&handle, &f.run, &paused));
        handle.access = DeliveryAccess::Author {
            slot: Default::default(),
            materials: vec![],
            auto: None,
        };
        assert!(!send(&handle, &f.run, &preparing));
    }
}
