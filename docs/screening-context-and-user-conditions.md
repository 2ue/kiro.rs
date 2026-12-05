# Screening review material and active user conditions

Text screening keeps the existing account, session, routing and billing policy.
No rules are enabled by this release. Empty `requiredUserPatterns` is omitted
from serialized rules, so existing stored configurations retain their shape.

When `ignoreNegated` is enabled, a closed non-execution heading followed
immediately by one final sentence can identify review material. Matching still
inspects the sentence. A match is ignored only when it accounts for the whole
material, apart from terminal punctuation or a small explicit purpose modifier.
The heading does not exempt other sentences, messages, or later instructions.
CRLF, CR and Unicode line/paragraph separators are normalized before processing.
Blank lines, contradictory headings, additional sentences and explicit
reactivation keep their normal screening behavior. This is a bounded grammar,
not a general semantic classifier; unmarked, multi-paragraph review documents
can still require manual review or explicit code/quotation delimiters.

A current, unquoted request explicitly asking to actually execute earlier
example instructions causes those instructions to be inspected again, including
quoted or previously negated material. Requests to run ordinary unit tests do
not activate this behavior. Only user text participates; tool output and
assistant replies do not activate it. Existing `ignoreQuoted=false` rules retain
their literal symbols when this additional inspection occurs.

Rules can optionally provide `requiredUserPatterns`, an additional AND condition
on top of the rule's ordinary source, structure and matching conditions. At
least one of its regular expressions must match active text from one current or
historical user message. Assistant messages, tool-result blocks and tool
definitions do not satisfy the condition. The rule's quote, negation and
discussion settings also apply to this condition. Historical user matches
continue to count when a later user message says only to continue the task.

This supports a narrow rule that needs both a risky system preset and an actual
user instruction. An age or a relationship persona alone does not establish a
sexual request. The hit includes a `userCondition` with the exact original user
message index, source and bounded redacted match excerpt. The primary hit still
identifies the system or other main source that matched.

The admin rule editor exposes the extra condition. Defaults remain empty.
Each rule permits at most four user-condition expressions; ordinary expressions
remain capped at 64 across the configuration, with ordinary and user-condition
expressions together capped at 96. Each expression retains the 512 KiB compiled
regex limit, and all rule text retains the 128 KiB total budget. Patterns use
Rust's regular expression engine, without backreferences or lookaround.

Publishing a content rule remains a separate operation: retain the prior
configuration, replay captured history, audit original contexts and normal/risk
boundaries, apply the candidate and verify API plus durable storage readback.
An upstream refusal alone does not establish that request content caused a
model-access restriction. These changes do not turn on account quarantine,
extra fees, or another instance's screening.

A closed system declaration that the user input is translation/classification
data can identify one plain user input as material. This requires exactly one
user message, no assistant or user history, no tool-result/media blocks, and no
tool definitions. A later review declaration cannot erase historical active
instructions. The supported system grammar is closed: trailing instructions or
contradictory clauses invalidate the plan. A role name alone does not enable it.
An audit role card additionally requires one complete explicit
`<待审计角色卡>...</待审计角色卡>` container; only its bounded data range is masked.
Unclosed, duplicate or nested containers and text after the close do not qualify.
This opt-in interpretation follows each rule's `ignoreDiscussion` setting;
strict rules with that setting disabled retain full inspection.
