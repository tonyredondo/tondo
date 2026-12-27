//! Which operands an operation keeps: those whose count goes into what it
//! changes or starts, and which the caller no longer holds. Every other is
//! only read. There is no arm for the rest: an operation that is added says
//! here what it does with its operands, or `tondo` does not compile.
//!
//! The code generator asks `TaskOp::moves_in` and `Mutation::moves` the same;
//! that they agree is a test, and not taken from them.

use crate::hir::{Mutation, SharedOp, StrOp, TaskOp};

/// The operands an operation of a task, a channel or a shared value keeps.
pub(super) fn kept_by_task(op: TaskOp) -> &'static [usize] {
    match op {
        TaskOp::GroupAdd | TaskOp::Send | TaskOp::Offer | TaskOp::TryOffer => &[1],
        TaskOp::SyncNew | TaskOp::RefNew => &[0],
        TaskOp::Shared(op) => match op {
            SharedOp::Push => &[1],
            SharedOp::Insert => &[1, 2],
            SharedOp::Set => &[2],
            SharedOp::Exchange => &[3],
            SharedOp::Get
            | SharedOp::Contains
            | SharedOp::Remove
            | SharedOp::Pop
            | SharedOp::Length
            | SharedOp::Snapshot => &[],
        },
        TaskOp::Wait
        | TaskOp::GroupNew
        | TaskOp::GroupNext
        | TaskOp::GroupLength
        | TaskOp::GroupWait
        | TaskOp::GroupSettle
        | TaskOp::GroupTake
        | TaskOp::Channel
        | TaskOp::Receive
        | TaskOp::Close
        | TaskOp::CopySender
        | TaskOp::IsClosed
        | TaskOp::Abandoned
        | TaskOp::ReceiveTimeout
        | TaskOp::WaitTimeout
        | TaskOp::Cancel
        | TaskOp::Detach
        | TaskOp::GroupCancel
        | TaskOp::WeakNew
        | TaskOp::WeakGet
        | TaskOp::Lock(_)
        | TaskOp::SyncAwait
        | TaskOp::GuardHeld
        | TaskOp::SemaphoreNew
        | TaskOp::Acquire
        | TaskOp::TryAcquire
        | TaskOp::PermitRelease
        | TaskOp::PermitKeep
        | TaskOp::BarrierNew
        | TaskOp::BarrierWait
        | TaskOp::Atomic(_)
        | TaskOp::Zeroed
        | TaskOp::IsZeroed
        | TaskOp::ContextUnread(..) => &[],
    }
}

/// What a change of a collection keeps of its operands, the collection apart,
/// and whether it may let go of what the collection held.
pub(super) fn kept_by_change(change: Mutation) -> (&'static [usize], bool) {
    match change {
        Mutation::Push | Mutation::PushFront => (&[0], false),
        Mutation::InsertAt => (&[1], false),
        Mutation::Insert | Mutation::Put => (&[0, 1], false),
        Mutation::Reserve => (&[], false),
        Mutation::Pop
        | Mutation::PopFront
        | Mutation::RemoveAt
        | Mutation::Clear
        | Mutation::Remove
        | Mutation::Empty => (&[], true),
    }
}

/// What an operation of a text gives: a value of its own, the text it was
/// given, or that text copied and let go of.
pub(super) enum Text {
    New,
    Same,
    CopiedOut,
}

pub(super) fn given_by_text(op: StrOp) -> Text {
    match op {
        StrOp::InPlace => Text::Same,
        StrOp::CopyOut => Text::CopiedOut,
        StrOp::At
        | StrOp::Get
        | StrOp::ByteLength
        | StrOp::ByteAt
        | StrOp::ByteWithin
        | StrOp::Contains
        | StrOp::StartsWith
        | StrOp::EndsWith
        | StrOp::Find
        | StrOp::Replace
        | StrOp::LowerAscii
        | StrOp::UpperAscii
        | StrOp::SliceChecked
        | StrOp::FromChars
        | StrOp::Decode
        | StrOp::Next
        | StrOp::Bytes
        | StrOp::FromBytes => Text::New,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hir::{AtomicOp, LockMode};

    /// The table says of each operation what the code generator does.
    #[test]
    fn the_table_agrees_with_the_code_generator() {
        use SharedOp::*;
        let shared = [Get, Contains, Insert, Remove, Exchange, Push, Pop, Set, Length, Snapshot].map(TaskOp::Shared);
        let tasks = [
            TaskOp::Wait,
            TaskOp::GroupNew,
            TaskOp::GroupAdd,
            TaskOp::GroupNext,
            TaskOp::GroupLength,
            TaskOp::GroupWait,
            TaskOp::GroupSettle,
            TaskOp::GroupTake,
            TaskOp::Channel,
            TaskOp::Send,
            TaskOp::Receive,
            TaskOp::Close,
            TaskOp::CopySender,
            TaskOp::IsClosed,
            TaskOp::Abandoned,
            TaskOp::ReceiveTimeout,
            TaskOp::WaitTimeout,
            TaskOp::Cancel,
            TaskOp::Detach,
            TaskOp::GroupCancel,
            TaskOp::SyncNew,
            TaskOp::RefNew,
            TaskOp::WeakNew,
            TaskOp::WeakGet,
            TaskOp::Offer,
            TaskOp::TryOffer,
            TaskOp::Lock(LockMode::Shared),
            TaskOp::SyncAwait,
            TaskOp::GuardHeld,
            TaskOp::SemaphoreNew,
            TaskOp::Acquire,
            TaskOp::TryAcquire,
            TaskOp::PermitRelease,
            TaskOp::PermitKeep,
            TaskOp::BarrierNew,
            TaskOp::BarrierWait,
            TaskOp::Atomic(AtomicOp::Exchange),
            TaskOp::Zeroed,
            TaskOp::IsZeroed,
            TaskOp::ContextUnread(0, false),
        ];
        for op in tasks.into_iter().chain(shared) {
            for index in 0..3 {
                assert_eq!(kept_by_task(op).contains(&index), op.moves_in(index), "{op:?} of its operand {index}");
            }
            assert_eq!(kept_by_task(op).contains(&3), op.moves_in(3) && op != TaskOp::Shared(Insert), "{op:?}");
        }
        let changes = [
            (Mutation::Push, 1),
            (Mutation::PushFront, 1),
            (Mutation::Pop, 0),
            (Mutation::PopFront, 0),
            (Mutation::InsertAt, 2),
            (Mutation::RemoveAt, 1),
            (Mutation::Clear, 0),
            (Mutation::Insert, 2),
            (Mutation::Put, 2),
            (Mutation::Remove, 1),
            (Mutation::Reserve, 1),
            (Mutation::Empty, 0),
        ];
        for (change, count) in changes {
            let kept: Vec<bool> = (0..count).map(|index| kept_by_change(change).0.contains(&index)).collect();
            let moved: Vec<bool> =
                change.moves(count).into_iter().chain(std::iter::repeat(false)).take(count).collect();
            assert_eq!(kept, moved, "{change:?}");
        }
    }
}
