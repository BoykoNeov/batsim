# Phase 13, slice B — the many-particle cell past full

**Status: predictions registered 2026-12-23, before the engine changes.** Plan:
`phase-13-past-full.md`; slice A's score is in its addendum. `SNAPSHOT_VERSION` 31 → 32.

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
