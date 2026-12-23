# Phase 13 slice C — the `Dfn` past full

**Status: BUILT and SCORED 2026-12-23** (addendum below): ten of eleven predictions met; a
charging step costs about 3 %, not under 2. Found beside them: metal is left at the end of a discharge
after the 3C overcharge. The cold hold of `dfn-cold-hold.md` converges. Predictions were registered the same day,
before the engine changes. Plan:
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

# Addendum — built and scored (2026-12-23)

Tests: `crates/sim-data/tests/overcharge_dfn.rs`, `cold_hold.rs`, `snapshot_version.rs`.

## What was built differently from the design above

* **The solve has a second form near a charge edge.** With the edge alone the charge converged, and
  the discharge or the hold after it did not (up to 2256 steps). The Butler–Volmer row
  `j = 2·i0(c_s(j))·sinh(scale·η)` is not monotone in `j` at a surface a hair short of full that the
  potential asks to discharge: the exchange current rises there as the square root of the room left,
  so the residual falls, then rises, and a Newton started short of that minimum walks the surface to
  full, where no root is. The same equation written `asinh(j/2·i0) = scale·η` is monotone and has the
  same root. A step that starts with a node within 1e-5 of its edge is solved in that form; a charge
  or rest that fails with a node there is tried again in it. The stored tangent always comes from the
  ordinary rows.
* **Two more starting points**, for steps that start there and still fail: the cell at rest (at a
  current reversal the last field has every full node held about a volt away), and from it the current
  raised in eighths (a voltage hold's first trial asked 36–43 A of the cell, which failed above 20 A
  and left the hold's first two one-second steps unconverged).
* **Stripping counts from 0 V**, not from `min(0, w_e)`: only a held node uses the edge as reference.
* **A discharge that starts inside the window does none of this**, by a test at the head of the step
  (`reaches_edges`). It cannot reach an outlet, and one driven past empty can fail with its iterates
  anywhere: with the new branches live, the scattered 1S3P of `dfn_parallel_long_step.rs`, already
  unconverged at that point on the old engine, went past its current bound at minute 35.

* **Where the solve still fails, the edges and outlets are set aside** and the old rows' answer is
  committed, nothing booked past full, flagged unconverged (`solve_or_set_aside`). It is the rule
  `plating-unconverged-runaway.md` set for plating, for the same reason: what the new branches made of
  an unconverged field ran to NaN.
* **A film takes no more lithium than its node's particle holds** (`dfn::grow_film`). Not this slice's
  physics: found by its suite, below.

## Found on the way: the film could take lithium that was not there

`plating_health.rs::a_filmed_reaction_cell_grows_the_same_multiplier` (a filmed cell on the plating
reaction, 2C at −10 °C) committed NaN on the new engine. The cause is older. The film's growth reads a
potential that includes the film's own drop, so a film grown thick at the separator node feeds itself:
on step 129, a converged one, a single 10 s tick took it from 1.3 µm to 3e5 m and took 1e11 times the
particle's capacity out of it. The engine before the slice did the same, failed on 570 of the 700 steps
and stayed finite by luck. With the bound every step of that charge converges, there and at 1.5C and at
0 °C 2C. After the 2C charges, 33 (−10 °C) and 100 (0 °C) of the rest's 100 steps do not, the electrolyte
having run dry: the limit `plating-unconverged-runaway.md` records. A film past a micrometre is still the
growth law run far outside its fit; the bound makes it conserve lithium, not right.

## Scores

1. **Met.** 480 short in-window runs hashed against the engine before the slice (25 and 0 °C, both
   plating models, 1S1P and 1S2P, five demands, steps of 0, 1, 60 and 600 s): 472 bit-identical; the
   other 8 are the 600 s charges from 0.8 that go past full. Every golden is unchanged. Tests that moved:
   * `dfn_electrolyte_limit.rs`: the charge on past full, flagged `SURFACE_OUT_OF_RANGE` from 250 s (3C)
     and 2090 s (1C), is never flagged now; the test is inverted, with the oxidation as its control.
   * `surface_gap.rs`: the `Dfn` arm charges for 700 s, not 3000, as the `Spm`'s does since slice A. Its
     negative rests at a gap of 6.2e-5, not under 1e-6: 96 % of the metal is still there two hours on,
     going back into the graphite, so the gradient is real. Its bound is 1e-4.
   * `plating_dfn.rs::the_lithium_ledger_closes`: 2C at 0 °C oxidises 0.29 % of the charge, so the
     positive's side now counts it; same 1e-9 bar.
   * `cold_hold.rs`: the test ignored since it was written runs, and passes.
   * `snapshot_version.rs`, for v33. `dfn_parallel_long_step.rs`, expected to move, did not.
2. **Met.** Nothing outside `[0, c_max]` in any run; no `SURFACE_OUT_OF_RANGE`.
3. **Met.** 0 unconverged, in all four census runs.
4. **Met.** The book closes to 8.9e-10 (1C) and 5.2e-10 (3C) of the charge on the threshold, 1.2e-11
   and 1.1e-13 on the reaction. Without metal and oxidation it is out by 0.44–0.58.
5. **Met.** 1.1 J of 23.2 kJ at 1C, 2.7 J of 36.1 kJ at 3C (22.9 and 33.9 kJ on the reaction); the
   oxidation's share is 17.9–24.9 kJ.
6. **Met.** 1C after 2088 s, 3C after 568 s, 1C on the reaction after 2092 s; every step converged.
7. **Met as registered, and not in general.** After 1C the discharge converges on every step, reaches
   2.5 V in 4937 s, and the last metal goes 22 s before that. **After 3C a quarter of the metal is left
   at the cut-off**, all at the node by the separator; two hours of rest puts 93 % of it into the
   graphite. The test holds both. "Metal first", as on the `Spm`, is not what the law does here.
8. **Met.** Charge, discharge and the 4.2 V hold, at 1 s, 15 min and 1 h: 0 unconverged.
9. **Met.** Worst 1.9e-9 over charging and stripping, both plating models, both forms of the rows. The
   tangent the probe takes off the step is the step's, as before.
10. **Missed on a charge.** 1S1P, 1 s steps from half full, voltages bit-identical, best of eight
    alternating rounds of seven: 290.5 → 287.5 µs discharging, 282.5 → 291.5 µs charging (+3 %). An
    earlier set read +1.6 % and +2.6 %. Single rounds on this machine scatter by far more than that.
11. **Met, better than promised.** `cold_hold.rs::a_cold_hold_leaves_a_discharge_that_converges`, never
    green before, passes: 0 hold steps out of range and 0 unconverged steps, on the fine grid with
    plating on at 0 °C and −10 °C and on the recommended grid. By this note's own rule slice D is then
    a note and a test, and the test exists.

**Not measured.** The flat the design warned about (a whole electrode between its edge and its outlet)
was never met on the LG M50, whose positive reaches the onset before it empties; no other chemistry has
a `[dfn]`. The packs of prediction 8 are the only ones run past full.
