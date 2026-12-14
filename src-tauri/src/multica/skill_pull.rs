//! Lifecycle of one remote SKILL pull. Only the read-only preparation can be dropped.
use std::{future::Future, sync::Mutex};

use serde::Serialize;
use tokio_util::sync::CancellationToken;

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum SkillPullEvent {
    Registered {
        registration: u64,
    },
    Progress {
        done: usize,
        total: usize,
        item: MulticaPullItemResultVm,
    },
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MulticaPullItemResultVm {
    pub id: String,
    pub name: String,
    pub outcome: &'static str,
    pub reason: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct MulticaPullReportVm {
    pub results: Vec<MulticaPullItemResultVm>,
}

#[derive(Default)]
pub struct MulticaSkillPullCancel(Mutex<(u64, Option<CancellationToken>)>);

#[derive(Debug)]
pub(super) struct SkillPullBusy;

struct Registration<'a> {
    slot: &'a MulticaSkillPullCancel,
    id: u64,
    token: CancellationToken,
}

impl Drop for Registration<'_> {
    fn drop(&mut self) {
        let mut slot = self.slot.0.lock().expect("skill pull slot poisoned");
        if slot.0 == self.id {
            slot.1 = None;
        }
    }
}

impl MulticaSkillPullCancel {
    fn register(&self) -> Result<Registration<'_>, SkillPullBusy> {
        let token = CancellationToken::new();
        let mut slot = self.0.lock().expect("skill pull slot poisoned");
        if slot.1.is_some() {
            return Err(SkillPullBusy);
        }
        slot.0 += 1;
        slot.1 = Some(token.clone());
        Ok(Registration {
            slot: self,
            id: slot.0,
            token,
        })
    }

    pub fn cancel(&self, registration: u64) {
        let slot = self.0.lock().expect("skill pull slot poisoned");
        if slot.0 == registration
            && let Some(token) = &slot.1
        {
            token.cancel();
        }
    }

    /// Only `prepare` performs remote reads. Calling `install` is the
    /// commit boundary: after that we always await its real result before checking the next ID.
    pub(super) async fn run<S, E, Bundle, Scan, Prepare, Install>(
        &self,
        ids: Vec<String>,
        scan: impl FnOnce(CancellationToken) -> Scan,
        mut prepare: impl FnMut(String) -> Prepare,
        mut install: impl FnMut(&S, String, Bundle) -> Install,
        mut notify: impl FnMut(SkillPullEvent),
    ) -> Result<MulticaPullReportVm, E>
    where
        E: From<SkillPullBusy>,
        Scan: Future<Output = Result<S, E>>,
        Prepare: Future<Output = Result<Bundle, MulticaPullItemResultVm>>,
        Install: Future<Output = MulticaPullItemResultVm>,
    {
        let registration = self.register()?;
        notify(SkillPullEvent::Registered {
            registration: registration.id,
        });
        let token = &registration.token;
        // Dropping a spawn_blocking handle would detach its disk scan. Keep admission
        // until it actually exits, even when cancellation arrives during the scan.
        let scanned = if token.is_cancelled() {
            None
        } else {
            let result = scan(token.clone()).await;
            if token.is_cancelled() {
                None
            } else {
                Some(result?)
            }
        };
        let total = ids.len();
        let mut results = Vec::with_capacity(total);
        for id in ids {
            let item = if let Some(local) = scanned.as_ref().filter(|_| !token.is_cancelled()) {
                match token.run_until_cancelled(prepare(id.clone())).await {
                    Some(Ok(bundle)) if !token.is_cancelled() => install(local, id, bundle).await,
                    Some(Err(result)) => result,
                    _ => cancelled(id),
                }
            } else {
                cancelled(id)
            };
            notify(SkillPullEvent::Progress {
                done: results.len() + 1,
                total,
                item: item.clone(),
            });
            results.push(item);
        }
        Ok(MulticaPullReportVm { results })
    }
}

fn cancelled(id: String) -> MulticaPullItemResultVm {
    MulticaPullItemResultVm {
        name: id.clone(),
        id,
        outcome: "skipped",
        reason: Some("multica.skill.cancelled".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[tokio::test]
    async fn cancel_during_initial_scan_does_not_start_any_install() {
        let slot = MulticaSkillPullCancel::default();
        let id = Cell::new(0);
        let writes = Cell::new(0);
        let writes = &writes;
        let scan_finished = Cell::new(false);
        let report = slot
            .run(
                vec!["a".into(), "b".into()],
                |_| async {
                    slot.cancel(id.get());
                    assert_busy(&slot).await;
                    tokio::task::yield_now().await;
                    scan_finished.set(true);
                    Ok::<_, SkillPullBusy>(())
                },
                |_| async { Ok(()) },
                |_, name, ()| async move {
                    writes.set(writes.get() + 1);
                    created(name)
                },
                |event| {
                    if let SkillPullEvent::Registered { registration } = event {
                        id.set(registration)
                    }
                },
            )
            .await
            .unwrap();
        assert!(
            scan_finished.get(),
            "must not detach the active blocking scan on cancellation"
        );
        assert_eq!(writes.get(), 0);
        assert!(
            report
                .results
                .iter()
                .all(|r| r.reason.as_deref() == Some("multica.skill.cancelled"))
        );
        assert_eq!(report.results.len(), 2);
    }

    #[tokio::test]
    async fn cancel_abandons_network_prepare_without_installing() {
        let slot = MulticaSkillPullCancel::default();
        let registration = Cell::new(0);
        let prepared = Cell::new(0);
        let report = slot
            .run(
                vec!["a".into(), "b".into()],
                |_| async { Ok::<_, SkillPullBusy>(()) },
                |_| async {
                    prepared.set(prepared.get() + 1);
                    slot.cancel(registration.get());
                    std::future::pending::<()>().await;
                    Ok(())
                },
                |_, _, ()| async { panic!("cancelled preparation must not write") },
                |event| {
                    if let SkillPullEvent::Registered { registration: id } = event {
                        registration.set(id)
                    }
                },
            )
            .await
            .unwrap();
        assert_eq!(prepared.get(), 1);
        assert_eq!(report.results.len(), 2);
        assert!(report.results.iter().all(|r| r.outcome == "skipped"));
    }

    #[tokio::test]
    async fn cancel_during_install_reports_the_real_result_and_never_starts_next_item() {
        let slot = MulticaSkillPullCancel::default();
        let registration = Cell::new(0);
        let prepared = Cell::new(0);
        let report = slot
            .run(
                vec!["first".into(), "next".into()],
                |_| async { Ok::<_, SkillPullBusy>(()) },
                |_| {
                    prepared.set(prepared.get() + 1);
                    async { Ok(()) }
                },
                |_, id, ()| {
                    let (slot, registration) = (&slot, registration.get());
                    async move {
                        slot.cancel(registration);
                        assert_busy(slot).await;
                        tokio::task::yield_now().await;
                        created(id)
                    }
                },
                |event| {
                    if let SkillPullEvent::Registered { registration: id } = event {
                        registration.set(id)
                    }
                },
            )
            .await
            .unwrap();
        assert_eq!(prepared.get(), 1);
        assert_eq!(report.results[0].id, "first");
        assert_eq!(report.results[0].outcome, "created");
        assert_eq!(report.results[1].id, "next");
        assert_eq!(
            report.results[1].reason.as_deref(),
            Some("multica.skill.cancelled")
        );
    }

    #[test]
    fn late_cancel_and_drop_only_target_the_same_registration() {
        let slot = MulticaSkillPullCancel::default();
        let first = slot.register().unwrap();
        let old_id = first.id;
        assert!(slot.register().is_err());
        assert!(!first.token.is_cancelled());
        drop(first);
        let fresh = slot.register().unwrap();
        slot.cancel(old_id);
        assert!(!fresh.token.is_cancelled());
        slot.cancel(fresh.id);
        slot.cancel(fresh.id);
        assert!(fresh.token.is_cancelled());
        let last = fresh.id;
        drop(fresh);
        slot.cancel(last);
        assert!(slot.0.lock().unwrap().1.is_none());
    }

    async fn assert_busy(slot: &MulticaSkillPullCancel) {
        let scans = Cell::new(0);
        let overlapping = slot
            .run(
                vec![],
                |_| async {
                    scans.set(scans.get() + 1);
                    Ok::<_, SkillPullBusy>(())
                },
                |_| async { Ok(()) },
                |_, _, ()| async { unreachable!() },
                |_| {},
            )
            .await;
        assert!(
            overlapping.is_err(),
            "overlapping pull must be rejected during the active scan/install"
        );
        assert_eq!(scans.get(), 0);
    }

    fn created(id: String) -> MulticaPullItemResultVm {
        MulticaPullItemResultVm {
            name: id.clone(),
            id,
            outcome: "created",
            reason: None,
        }
    }
}
