# LenaOS Lean proofs (bundle 2)

Small critical-property models, compiled with core Lean only (no
Mathlib, no `sorry`):

```sh
lean LenaOS/Critical.lean
```

Covered decision cores:

- face+PIN unlock requires PIN **and** face match **and** liveness;
- Google Drive mirror defaults off, and sync requires
  enabled + configured + unlocked;
- notification/WireGuard replay counters strictly increase;
- bounded queues remain within their cap;
- filtered SMB path components contain no `..` or drive colon;
- the SD/USB installer may write only after backup verification;
- on-screen-keyboard hits lie inside the panel.

Scope limit: these prove properties of the small models above.
They do not prove the whole Rust kernel, cryptographic primitives,
USB/SMB/WireGuard wire behaviour, or hardware behaviour. Those are
covered (where feasible) by `bundle2test` and `tests/bundle2.py`.
