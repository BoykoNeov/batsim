# Phase 13, slice B — the many-particle cell past full

**Status: BUILT and SCORED 2026-12-23 (§"The score"): nine of eleven predictions met; runaway at 1C
and 3C missed (the cell sheds the heat; 5C ignites), and the hand-over between particles is real but
too quick for a trajectory to show.** Predictions registered the same day, before the engine changed.
Plan: `phase-13-past-full.md`. `SNAPSHOT_VERSION` 31 → 32. Next: slice C, the `Dfn`.

## What slice A does not carry over

The `Spm` has one positive particle and one step. This cell has `N` positive particles sharing a
potential, and cuts a long step into sub-steps. So:

* **The negative is the `Spm`'s, over the whole step.** One particle, one edge, deposition for the
  rest, metal stripped first: slice A's functions, called. Its share is constant over the step, as
  the reversal's is.
* **The positive is divided afresh in every sub-step.** Each particle has its own edge — the charge
  current that takes its surface to the clamp's margin, or its bulk to empty, over the sub-step.
  With each particle's potential falling in its current, the particle carries
  `x_k(φ) = max(e_k, its intercalation current at φ)`, the electrolyte `i_ox(φ)`, and the shared
  potential is the one root of `Σ x_k(φ) + i_ox(φ) = i_p`: the sum falls with `φ`.
* **A particle at its edge hands its surplus to its neighbours before the electrolyte gets any.**
  This is not a rule put in: the neighbours carry more as the potential rises, and the oxidation is
  exactly zero until it passes `U_ox`.

## How it is solved

1. The split that runs today. Where every share is inside its edge and the potential is at or below
   `U_ox`, its answer stands, bit for bit.
2. Otherwise the particles past their edges are held there and the rest re-split; a held particle
   raises the potential, so the held set only grows, and the loop ends in at most `N` rounds.
3. If that potential is above `U_ox`, or no particle is left free, the oxidation joins the split as
   one more element with its own curve (`oxidation_potential`), and step 2 runs again from an empty
   held set. With every particle at its edge the oxidation carries the remainder in closed form.

The solver under all three is the one the split has: tangent passes, then the bracketed search.
**One particle takes the `Spm`'s own division instead**, so it stays that model bit for bit.

A read where no time passes holds the reversal's, the deposition's and the oxidation's last currents,
and holds each particle at the current that puts its *stored* surface on the edge. For a particle the
step stopped at its edge that is the same current, so the read needs no new state per particle.

**Heat.** At the end instant: slice A's booking with the positive's mean bulk potential, and the
exchange term the cell already has. The step mean: slice A's trapezoid on a step of one sub-step. On
a longer step during which the electrolyte oxidised the shares change inside the step — a 15 min
step may oxidise only in its last minutes — so the positive's heat is summed over the sub-steps
instead, each at its end.

## Not in this slice

The other edge of a positive particle — full, on a discharge — has no outlet in this phase's plan and
is left as it is; how far a particle goes past it is measured and recorded.

## Predictions (registered before the engine changes)

1. **Bit-identical until an edge or `U_ox` is reached.** Every golden and every test outside the
   overcharge regime passes unchanged. Expected to move:
   `ensemble.rs::one_particle_is_the_single_particle_model_bit_for_bit` (its past-full case goes
   **back to 200 steps and passes**), and `a_hard_charge_into_a_full_electrode_keeps_its_particles_bounded`,
   whose bound tightens from ±0.1 to `[0, c_max]`.
2. **No stock outside `[0, c_max]`** on LFP (20 particles, σ 0.2) at 1C and 3C, BMS off: every
   shell of every particle to 1e-12, every step.
3. **The lithium book closes** (negative + positive + metal − oxidised) to 1e-9 of the charge passed.
4. **The energy ledger closes** to the bar of this cell's existing ledger test.
5. **Surplus goes to neighbours first**: on a charge through full, there are steps with at least one
   particle at its edge and no oxidation, and the oxidation starts only once **every** particle is at
   its edge — on LFP, whose particles at empty sit near 3.7–3.9 V, well under `U_ox`.
6. **A BMS-off overcharge reaches runaway** under a thermal network at 1C and 3C (not timed).
7. **A cell stopped at its edges gives the lithium back**: a 1C discharge after the overcharge
   converges on every step, strips the metal first, and reaches the cut-off.
8. **The pack converges past full**: a scattered 1S2P charging at 1C a cell, and a single cell held
   at 3.5 V, at 1 s, 15 min and 1 h; the 1S2P discharging at C/2 a cell at 1 s and 15 min. The
   discharge at 1 h is measured and not barred: it re-enters the two-phase curve, where this cell's
   end-of-step voltage is known to rise with current at that step length.
9. **The probe and the step agree bit for bit past full too**, at one sub-step and at many.
10. **Cost**: inside the window under 3 % on a discharge and under 10 % on a charge (the edges are
    computed there).
11. **`U_ox`'s sizing rule holds on this cell**: the highest positive potential its window reaches at
    its rated 1C charge is at least 0.2 V under 4.57 V.

## The score

`sim-data/tests/overcharge_ensemble.rs`, two unit tests in `ensemble.rs`, and the suite. The figures
are what they print, on the shipped LFP cell, 20 particles, σ 0.2, seed 9.

1. **Met.** Every golden and every test outside the overcharge regime passes unchanged. The one-particle
   comparison is back to 200 steps and bit for bit the `Spm`; the hard charge's bound is now 0. Beside
   the suite, 240 runs were hashed over every step's telemetry against the engine before the slice
   (LFP and LG M50, 20 particles, one and two cells, five demands, 0 s to 5 min): 238 identical, and
   the two that part are the 5 min charges driven past full, which the old engine flagged
   `SURFACE_OUT_OF_RANGE`.
2. **Met.** Pushed 1.2 A·h from 0.95: worst 0 outside, no surface flag, no unconverged step.
3. **Met.** 5.8e-13 (1C) and 5.5e-14 (3C) of the charge passed; 0.66 and 0.41 without the metal and the
   oxidised moles.
4. **Met.** 0.006 J out of 20.0 kJ of heat at 1C, 0.015 of 21.1 kJ at 3C.
5. **Half met, half missed as worded.** The electrolyte oxidised only with all 20 at their edges. But
   no step of a trajectory showed one particle held and the electrolyte idle, down to 0.02 s: they
   reach the edge together. A particle's share settles on its edge — its diffusion limit — while its
   surface is still emptying, so the handing-over is done by the potential before anyone is held.
   At one instant, sweeping the current finds the order: 1, 2, … 15 particles held, nothing oxidised,
   within 3e-6 of the current at which the oxidation starts
   (`a_held_particle_hands_on_before_the_electrolyte_oxidises`).
6. **Missed.** No runaway at 1C (332 K) or 3C (402 K): the overcharge makes about 12 W and 37 W, an
   exposed cell sheds 0.35 W/K, and onset is 125 K up. **At 5C it ignites, after 364 s.** The
   prediction carried the LG M50's result over without this sum. The heat is the outlets' own; what
   an LFP cell needs to ignite on it is a high rate or less cooling. The phase's exit ("reaches
   runaway … under a thermal network") holds for this model at 5C, not at every rate.
7. **Met.** The discharge reaches the cut-off in 3660 s, converged on every step, the metal first and
   none left.
8. **Met**, and the 1 h discharge that was not barred converged too: 0 unconverged of 36 steps.
9. **Met**, at 1, 5, 37.5 and 300 s, charging, resting and discharging; and a read where no time passes
   after each reads the step's own voltage to 1 µV.
10. **Met.** 1C at 1 s steps from half full, 20 particles, best of two rounds of seven,
    the commit before the slice against this one: 142.9 → 142.6 µs per step discharging, 133.5 →
    137.2 µs charging (+3 %), the voltages identical. Four cores were shared with a test suite. Read again with nothing else running, best of six rounds:
    164.8 → 161.6 µs and 155.2 → 159.7 µs (+3 %).
11. **Met.** 3.838 V at 1C, 0.73 V under the onset.

**Also measured.** The LG M50 as twenty particles reaches the onset *before* its particles are empty
and shares the current between them and the electrolyte for 1402 of 1816 one-second steps: inside its
edges, book closed to 2e-12, a snapshot taken there continuing bit for bit, and the same at 60 s steps.
A 1C charge across full on the thermal network ends 900 s later at 329.45 K in 1 s steps and within
1 K of that up to 300 s steps; one 900 s step reads 4.3 K low, the heat having started partway
through it. **The other edge** — a full particle on a discharge — is not reached: over a full discharge
at 1C and 3C no shell passed 0.959 of `c_max`, because this cell's graphite runs out first.

**An LFP cell does not discharge itself through the oxidation** as the LG M50 does (slice A's
addendum): its emptied positive rests near 3.7 V, far under the onset.
