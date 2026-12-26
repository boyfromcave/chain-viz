CHANGES NEEDED
Independent review of PR 22 (tests/rpc15.rs only), head 22601324c0af2871b3c3a8a7ded051bc9ebdd885, base upgrade/pqready.
Diff against origin/upgrade/pqready: 1 file, tests/rpc15.rs, +548. No change to src.

## Runs (at 22601324, clean tree)
- cargo fmt --check: exit 0.
- cargo clippy --all-targets --locked -- -D warnings: exit 0, no warnings.
- cargo test --locked: all pass, 87 tests in total (lib 57, chain_model 3, hardening 5, pq_vectors 4,
  readonly_gate 2, replay 2, revenue_reconcile 2, rpc15 6, ui_served 1, yb_budget 2, yb_classify 3).

## Fault injection in src/pq.rs block_pq_bytes (each reverted; tree checked clean with git diff afterwards)
- Fault A, skip the multisig scriptSig (filter changed to `scriptsig_scheme(b).is_some() && multisig_scriptsig(b).is_none()`):
  bonsai_and_falcon_multisig_block_displayed FAILS at tests/rpc15.rs:277, left 7902, right 11152.
  The assert_ne at line 282 would fail too (pq_bytes == dropped total). The other 5 rpc15 tests pass.
- Fault B, count the multisig scriptSig twice (add its length again when multisig_scriptsig matches):
  bonsai_and_falcon_multisig_block_displayed FAILS at tests/rpc15.rs:277, left 14402, right 11152.
- Byte counts from the fixtures: Bonsai spend scriptSig 7902 bytes, Falcon multisig sigops[0] scriptSig 3250 bytes, total 11152.
  The expected value comes from the fixture hex length (len/2), not from src, so the check is independent of the code under test.

## Assertion review
1. rpcversion 15: non-vacuous. It checks KNOWN_RPC_VERSION == 15 and MODELLED_RPC_VERSIONS contains 15, parses a typed YedInfo at
   15 and at 14, and pins the UI list `KNOWN_RPCVERSIONS = [9..15]` in ui/panels/health.js. Each of these fails if 15 is removed.
2. Bonsai/multisig block: non-vacuous. pqpkh scheme == SCHEME_BONSAI, decoding the address round-trips to the same hash,
   decode_multisig matches the policy parsed from the script, pq_bytes == 7902 + 3250 exactly, and dropping the multisig input
   gives exactly 7902 (assert_ne plus assert_eq). The pools, the revenue miner and the snapshot pqBytes are also pinned.
3. pqfeatures shapes (full, peerminimum only, missing Bonsai): VACUOUS with respect to src. `parse_pqfeatures` is defined in
   tests/rpc15.rs (lines 84-110), and nothing in src reads `pqfeatures` (grep shows no hits in src/ or ui/ apart from comments).
   The asserts on peerminimum, maxk, maxn and useheight check the test's own json! literal against the test's own parser.
   The only production behaviour exercised is that BlockchainInfo deserializes and keeps unknown keys in its flattened `extra`.
   No change to src's handling of pqfeatures can make these asserts fail, because src has none.
4. Older node without pqfeatures: the unit part passes trivially for the same reason: src never looks for the key.
   The live test (live_older_node_without_pqfeatures) does give real coverage: the binary comes up against an rpcversion-14
   mock, reaches height 1, and passes the UI smoke test.
5. The PR body says "getblockchaininfo.pqfeatures is read from the documented object"; chain-viz does not read it.
   That claim is inaccurate.

## Changes requested
- Either add a production reader for pqfeatures in src (out of scope for a tests-only PR) and test that reader instead of a
  test-local copy, or reduce the pqfeatures test to what src does (BlockchainInfo parses with and without the key, and
  extra keeps it), and correct the PR description.
- Minor: live_beta7_blocks_displayed_without_crash checks only `pqBytes > 0`. Pin it to 11152 as in the unit test.
- Minor: `let _ = ms_addr;` (line 532) is dead. Assert the multisig payee in /api/revenue or remove it.
- Minor: `vault.on_block(&full)` (line 302) discards its result, so the vault model is exercised for no panic only.
- Minor: the stderr capture `_log` is never printed, so a failing live test loses chain-viz's log. Include it in the panic message.
