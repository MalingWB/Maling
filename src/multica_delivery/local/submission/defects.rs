//! One creation per confirmed proposal position; only created IDs are facts.

use uuid::Uuid;

use super::super::{DeliveryRecord, DeliveryTask, StoreError};
use super::{Halt, Stop};
use crate::multica_delivery::{Delivery, NewDefect};

pub struct CreateDefectRequest<'a> {
    pub task: &'a DeliveryTask,
    pub revision: u64,
    pub operation_id: Uuid,
    pub ordinal: usize,
    pub defect: &'a NewDefect,
}

pub enum CreateDefectReply {
    Confirmed(DefectConfirmation),
    Rejected,
    Unknown,
}

pub struct DefectConfirmation {
    pub task: DeliveryTask,
    pub revision: u64,
    pub operation_id: Uuid,
    pub ordinal: usize,
    pub defect_id: Uuid,
}

/// Defects the draft proposes to create, in the order they are created.
pub(super) fn proposals(record: &DeliveryRecord) -> &[NewDefect] {
    match &record.draft {
        Some(Delivery::Fail { defects, .. }) => defects,
        _ => &[],
    }
}

fn existing(record: &DeliveryRecord) -> &[Uuid] {
    match &record.draft {
        Some(Delivery::Fail { bug_ids, .. }) => bug_ids,
        _ => &[],
    }
}

/// `ordinal` and `defect` are one entry of the draft's proposals; a reply counts only
/// for exactly this task, revision, call and position.
pub(super) fn create(
    record: &DeliveryRecord,
    revision: u64,
    operation_id: Uuid,
    ordinal: usize,
    defect: &NewDefect,
    send: impl FnOnce(CreateDefectRequest<'_>) -> CreateDefectReply,
) -> Result<Uuid, Halt> {
    let halted = |rejected| {
        let stop = if rejected {
            Stop::CreateDefectRejected { ordinal }
        } else {
            Stop::CreateDefectUnknown { ordinal }
        };
        Halt(stop, None)
    };
    let reply = send(CreateDefectRequest {
        task: &record.task,
        revision,
        operation_id,
        ordinal,
        defect,
    });
    match reply {
        CreateDefectReply::Rejected => Err(halted(true)),
        CreateDefectReply::Confirmed(receipt)
            if receipt.task == record.task
                && receipt.revision == revision
                && receipt.operation_id == operation_id
                && receipt.ordinal == ordinal
                && !receipt.defect_id.is_nil()
                && !existing(record).contains(&receipt.defect_id) =>
        {
            Ok(receipt.defect_id)
        }
        CreateDefectReply::Confirmed(_) | CreateDefectReply::Unknown => Err(halted(false)),
    }
}

/// The conclusion carries created defects as ordinary references, never as proposals.
pub(super) fn resolve(draft: &mut Delivery, created: &[Uuid]) -> Result<(), StoreError> {
    match draft {
        Delivery::Fail {
            defects, bug_ids, ..
        } if defects.len() == created.len() => {
            bug_ids.extend_from_slice(created);
            defects.clear();
        }
        Delivery::Pass { .. } | Delivery::Blocked { .. } if created.is_empty() => (),
        _ => return Err(StoreError::Corrupt),
    }
    Ok(())
}
