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


## Ordered supporting evidence

A rule can optionally add `requiredSequence`, another AND condition. Existing
rules omit it and retain their prior JSON shape and behavior. It is supported
only for current-user content rules, and never for repeated-request behavior.
The current user's own main rule still has to match. Supporting tool or
assistant content cannot independently block a request.

The sequence contains 2–8 strictly ordered historical steps. Its first step must
be an actual user text instruction. A step selects `user`, `assistant`, or
`tool_result`; all its `patterns` must match one message or one individual
result block, without concatenating unrelated blocks. User steps use the rule's
quote/negation/discussion handling. Assistant and tool-result steps are literal
supporting data: neither their quoted contents nor a refusal is promoted to a
user instruction. Thinking/signature blocks and tool definitions are excluded.

A tool-result step must reference one unique earlier assistant `tool_use` ID;
the call must occur after the preceding evidence step. Missing/reused IDs,
error results, wrong tool name or a nonmatching tool input cannot satisfy it.
`toolName` and `toolInputPatterns` can constrain the tool and input path. Tool
inputs are only matched and are never copied into public evidence. Each step
returns original message/block locations, linked call locations/name, and a
bounded redacted match excerpt.

Assistant/tool-result steps can additionally specify up to four
`forbiddenPatterns`. Any match makes only that exact indexed supporting
fragment ineligible for that step. This can distinguish a document's old
billing-abuse description followed by an explicit completed repair from a
currently proposed abusive workflow. It never exempts a different tool-result
block, another message, an independent rule, or a historical actual-user
instruction. User steps cannot use this field. Accepted step evidence records
`forbiddenPatternsChecked` alongside the original message/block index, proving
that the negative conditions were checked on the same fragment. An ineligible
sequence is not emitted as a fabricated blocking hit. Missing/empty lists are
omitted during serialization, preserving old configuration hashes.

`maxMessages` and `maxGapMessages` are bounded at 512, and `finalGapMessages` at
16; the latter ensures the last supporting step is close to the current user
turn. Matching uses an ordered frontier rather than recursive backtracking.
At most 128 blocks per message, 4096 tool IDs, 8192 evidence fragments and 16MiB
of text are considered. If an evidence bound is exceeded, that optional sequence
is unsatisfied; ordinary unrelated screening rules continue to run. This does
not change the request-size limit or disable the surrounding screening service.

Each step allows up to four same-fragment expressions, four supporting-fragment
negative expressions and four tool-input expressions. They share the existing 96-expression combined
budget, 512KiB per-expression compilation budget and 128KiB rule-text budget.
The rule editor accepts the optional sequence as JSON and applies server-side
validation before saving. Unknown properties are rejected.

A specific billing-abuse rule can therefore require a real project request,
linked documentation with a specific misuse purpose, later actual user
execution/progress, a nearby specific warning, and a current insistence on
continuing. The warning is contextual evidence, not proof by itself. Official
paid upgrades, static audits, authorized sandbox tests, arbitrary project names
and tool text alone must remain normal regression boundaries. These finite
conditions do not claim to resolve arbitrary multi-turn task semantics.
