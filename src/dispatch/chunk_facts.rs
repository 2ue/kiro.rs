#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct DownstreamChunkFacts {
    pub(crate) byte_len: u64,
    pub(crate) complete_events: u32,
    pub(crate) first_output_event: Option<u32>,
    pub(crate) has_terminal_event: bool,
    pub(crate) estimated_output_tokens: i32,
}

impl DownstreamChunkFacts {
    // Only valid when both sides end on a complete SSE event boundary.
    pub(crate) fn append_complete(&mut self, tail: Self) {
        if self.first_output_event.is_none() {
            self.first_output_event = tail
                .first_output_event
                .map(|index| self.complete_events.saturating_add(index));
        }
        self.byte_len = self.byte_len.saturating_add(tail.byte_len);
        self.complete_events = self.complete_events.saturating_add(tail.complete_events);
        self.has_terminal_event |= tail.has_terminal_event;
        self.estimated_output_tokens = self
            .estimated_output_tokens
            .saturating_add(tail.estimated_output_tokens);
    }
}

#[derive(Debug, Clone, Default)]
pub(crate) struct DownstreamChunkMailbox {
    pending: Option<DownstreamChunkFacts>,
}

impl DownstreamChunkMailbox {
    // Must run immediately before the inner Body stream yields that one chunk.
    pub(crate) fn publish(&mut self, facts: DownstreamChunkFacts) {
        assert!(
            self.pending.is_none(),
            "one outer poll consumes one yielded chunk"
        );
        self.pending = Some(facts);
    }

    // The body guard takes exactly once, then shares the value between its two methods.
    pub(crate) fn take(&mut self, actual_byte_len: usize) -> DownstreamChunkFacts {
        let facts = self
            .pending
            .take()
            .expect("every production chunk publishes facts");
        assert_eq!(
            facts.byte_len, actual_byte_len as u64,
            "chunk facts must match the actual yielded chunk"
        );
        facts
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merged_prefix_is_one_chunk_with_the_original_event_offset() {
        let mut prefix = DownstreamChunkFacts {
            byte_len: 11,
            complete_events: 2,
            ..DownstreamChunkFacts::default()
        };
        prefix.append_complete(DownstreamChunkFacts {
            byte_len: 17,
            complete_events: 3,
            first_output_event: Some(1),
            has_terminal_event: true,
            estimated_output_tokens: 4,
        });
        assert_eq!(prefix.complete_events, 5);
        assert_eq!(prefix.first_output_event, Some(3));
        let mut mailbox = DownstreamChunkMailbox::default();
        mailbox.publish(prefix);
        let forwarded = mailbox.take(28);
        assert_eq!(forwarded, prefix);
        assert!(mailbox.pending.is_none());
    }

    #[test]
    fn append_keeps_the_earliest_output_and_saturates_counts() {
        let mut facts = DownstreamChunkFacts {
            byte_len: u64::MAX - 1,
            complete_events: u32::MAX - 1,
            first_output_event: Some(2),
            estimated_output_tokens: i32::MAX - 1,
            ..DownstreamChunkFacts::default()
        };
        facts.append_complete(DownstreamChunkFacts {
            byte_len: 10,
            complete_events: 4,
            first_output_event: Some(0),
            has_terminal_event: true,
            estimated_output_tokens: 10,
        });
        assert_eq!(facts.byte_len, u64::MAX);
        assert_eq!(facts.complete_events, u32::MAX);
        assert_eq!(facts.first_output_event, Some(2));
        assert_eq!(facts.estimated_output_tokens, i32::MAX);
        assert!(facts.has_terminal_event);
    }

    #[test]
    #[should_panic(expected = "every production chunk publishes facts")]
    fn missing_facts_fail_instead_of_reparsing_bytes() {
        DownstreamChunkMailbox::default().take(1);
    }

    #[test]
    #[should_panic(expected = "one outer poll consumes one yielded chunk")]
    fn a_pending_chunk_cannot_be_overwritten() {
        let mut mailbox = DownstreamChunkMailbox::default();
        mailbox.publish(DownstreamChunkFacts::default());
        mailbox.publish(DownstreamChunkFacts::default());
    }

    #[test]
    #[should_panic(expected = "chunk facts must match the actual yielded chunk")]
    fn a_length_mismatch_is_an_explicit_invariant_failure() {
        let mut mailbox = DownstreamChunkMailbox::default();
        mailbox.publish(DownstreamChunkFacts {
            byte_len: 1,
            ..DownstreamChunkFacts::default()
        });
        mailbox.take(2);
    }

    #[test]
    fn history_suppression_does_not_publish_or_add_a_chunk() {
        let mut mailbox = DownstreamChunkMailbox::default();
        assert!(mailbox.pending.is_none());
        let output = DownstreamChunkFacts {
            byte_len: 9,
            complete_events: 1,
            ..DownstreamChunkFacts::default()
        };
        mailbox.publish(output);
        assert_eq!(mailbox.take(9), output);
    }
}
