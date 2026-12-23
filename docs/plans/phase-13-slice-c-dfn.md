# Phase 13 slice C — the `Dfn` past full

**Status: predictions registered 2026-12-23, before the engine changes.** Plan:
`phase-13-past-full.md` (slice C, "the main risk of the phase"). `SNAPSHOT_VERSION` 32 → 33.

## The defect

`phase-13-spike.md`: charged on past full with the BMS off, a `Dfn` node's particle ends at 1.79–1.83
of `c_max` and the positive at −0.22 to −0.25, 46 (1C) and 56 (3C) of 3600 steps unconverged. With
the plating reaction on, the negative still creeps 0.8–1 % past `c_max` and the positive still goes
below empty.

## The design

Everything happens at a node, as a function of that node's own unknowns, inside the one Newton. No
outer iteration, no active set carried between passes, no new unknown.

**The edge is a potential.** Over a step a particle's surface is affine in its current,
`c_s = c0 + β·j`, so the current that takes it to its edge is `j_e = (c_edge − c0)/β`. Butler–Volmer
carries exactly `j_e` at one value of `w = φ_s − φ_e`:

    w_e = U(c_edge) + asinh(j_e / 2·i0(c_edge, c_e)) / scale  (+ j_e·r_film)

Short of `w_e` the node's row is the one it has today. Past it the row is `j − j_e = 0`. The two meet
at `w_e`, so the current is continuous in the unknowns, and which branch holds is read off `w`, not
off `c_s`, which sits on the edge to rounding while the node is held.

* **This is not the taper** (`dfn-cold-hold-taper.patch`). That drove the exchange current to zero, so
  "no reaction" was a root and a full node could freeze. Here the exchange current at the edge is
  finite and the held branch exists only while the node is pushed past `w_e`: a discharge or a rest
  puts `w` back over it and the ordinary row gives the lithium back.
* **The edge is 1e-6 of `c_max`** ([`spm::SURFACE_EDGE`], the other porous models' own), not the
  `Dfn` clamp's 1e-10. At 1e-10, `c_max − c_s` is 3e-6 mol/m³ on numbers of 3e4, whose rounding is
  4e-12: the exchange current is known to about 1e-6 of itself, over a Newton tolerance of 1e-8. That
  is a candidate for the residual floor `dfn-cold-hold.md` measured and could not lower with
  iterations. At 1e-6 the same rounding is 1e-10.
* **Only the two charge-side edges move**: the negative's full and the positive's empty. The clamp at
  the other two (the positive filling on a hard discharge, which is the 3C cut-off's physics, and the
  negative emptying) keeps its 1e-10 and its behaviour. Out of scope, as the plan says.
* The surface edge alone is enough. Backward-Euler diffusion obeys a maximum principle, so with the
  surface and every shell inside at the start, and the surface inside at the end, every shell is.

**The negative's outlet.**

* *A cell on the threshold.* The deposition law of `[spm.overcharge]`, through Phase 12's own
  `plating_rate`, at `η = w − min(0, w_e)` — the owner's reference (the lower of 0 V and the full
  graphite's own potential), node by node. Zero at the edge and rising from it, so the node's total
  current is continuous and monotone in `w`. A node holding metal strips by the same law, capped at
  what it holds over the step. A node with no metal, short of its edge, adds nothing.
* *A cell on the plating reaction.* Phase 12's reaction, unchanged; only the edge is new.

So "metal first" on the next discharge is what the law does at each node, not a rule imposed on the
electrode, unlike the `Spm`.

**The positive's outlet.** The oxidation law at every positive node, exactly zero at and below
`U_ox`, added to that node's charge rows and to the electrolyte's mass row, its cation counted with
lithium's (the plan's modelling choice).

**A possible flat.** Where `w_e` falls short of the outlet's onset (a graphite full at under about
C/400; a positive empty below `U_ox`) a held node's current does not move with `w` in between. One
such node is harmless, its neighbours carry the change. If a whole electrode is there the Jacobian is
singular in that electrode's potential. Not expected on the LG M50, whose positive meets the onset
before it empties; to be measured, not assumed.

**Heat.** Deposition as plating is booked, `I_dep·U_n`. Oxidation takes nothing out of the positive,
so what `i·(U_eq − V)` counts as stored there is heat: `−I_ox·U_p`, with `I_ox ≤ 0`.

**State.** `DfnState` gains `metal_mol_m2` (one per negative node, on a threshold cell) and
`oxidised_mol`. The end-of-step tangent already comes off the Jacobian, so a zero-length read needs
no stored shares. `soc_true` counts the metal; `i_rejected_a` is the oxidation's current; the metal's
fade and short hazard go through the threshold model's keys, as on the other two models.

## Predictions

"Census" is a 1S1P LG M50, 25 °C, recommended grid, 1 s steps, 1C and 3C from 0.95 for 3.5 A·h, on
the threshold and on the reaction.

1. **Bit-identical until an edge or `U_ox`.** Every golden passes unchanged. A test moves only if it
   drives a negative surface within 1e-6 of full or a positive past an edge or the onset; expected
   among `surface_gap.rs` (its `Dfn` arm), `dfn_parallel_long_step.rs`, `dfn_electrolyte_limit.rs`,
   `cold_hold.rs` and the past-4.2 V cases of the `plating_*` files. Each is named with old and new
   figures.
2. **No stock outside `[0, c_max]`** on the census, to 1e-9 of `c_max`; no `SURFACE_OUT_OF_RANGE`.
   The reaction cell's 0.8–1 % creep is gone.
3. **Every census step converges** (46 and 56 unconverged before).
4. **The lithium book closes to 1e-7** of the charge passed: negative + positive + metal (and plated,
   dead) − oxidised. Looser than the `Spm`'s 1e-9 because the charge rows close to a Newton tolerance.
5. **The energy ledger closes to 1 % of the heat**, and would not without the oxidation's share.
6. **Runaway at 1C and at 3C** under a thermal network.
7. **A 1C discharge after the 1C census run converges on every step**, reaches the cut-off and leaves
   no metal.
8. **The pack converges past full**: a scattered 1S2P charging at 1C and discharging at C/2 a cell,
   and a 1S1P held at 4.2 V, at 1 s, 15 min and 1 h. The least sure: at an hour these solves are
   hard inside the window too.
9. **The Jacobian matches a central difference** in a held, depositing, stripping and oxidising state
   as well as the existing test asks inside the window, and a probe agrees with its step bit for bit.
10. **Cost**: under 2 % on a step inside the window.
11. **The cold hold** (slice D's bars, measured here, not promised): on the recommended grid no hold
    step out of range and no unconverged discharge step; on the fine grid with plating on, fewer than
    today. If both reach zero, slice D is a note and a test.
