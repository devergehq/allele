# Agent status contract

Locus owns this contract. Read it at
[devergehq/locus: docs/agent-status-contract.md](https://github.com/devergehq/locus/blob/master/docs/agent-status-contract.md).

Allele only reads the frames (`src/rich/locus_status.rs`) and must not extend the contract by itself.
It takes them from `hook_response` lines, and from `hook_success` attachments in a transcript. The
Session tab's panel shows them (`src/session_panel/now.rs`).
