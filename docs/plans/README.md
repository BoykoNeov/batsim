# `docs/plans/` — an index

Every slice of work in this repository leaves one of these behind: a design note written
*before* the run, with its predictions registered, and a results section written after,
with the predictions scored, a perturbation table showing which tests catch which break,
and a list of what was deliberately not built. They are the project's memory. The habit
that produced them is described in `CLAUDE.md`; where the project goes next is
`docs/ROADMAP.md`, which reads across these to list every hurdle they record as open.

How to read one: the results section is the part that matters, and the honest ones say
where a prediction failed. A **"Still open"** or **"Deliberately not done"** section at the
foot is the contract for the next slice. A struck-through item (`~~like this~~`) or a
**"Closed — see …"** line means a later document took it up; follow the pointer rather
than the original.

Grouped by what they are about. Within a group the order is chronological where it
matters (the phases) and alphabetical where it does not.


## Phase records

One per phase, the slice notes under it. Each records what was measured, what was built, and what was deliberately not.

| file | what it records |
| --- | --- |
| [`phase-2-thermal-bms.md`](phase-2-thermal-bms.md) | Phase 2 — thermal + BMS |
| [`phase-3-aging-faults.md`](phase-3-aging-faults.md) | Phase 3 — aging + faults |
| [`phase-4-server-wasm.md`](phase-4-server-wasm.md) | Phase 4 — headless server + browser demo |
| [`phase-5-godot.md`](phase-5-godot.md) | Phase 5 — Godot adapter |
| [`phase-6-porous-electrodes.md`](phase-6-porous-electrodes.md) | Phase 6 — porous electrodes (`Spm`) |
| [`phase-7-dfn.md`](phase-7-dfn.md) | Phase 7 — the electrolyte (`Dfn`) |
| [`phase-8-chemistries.md`](phase-8-chemistries.md) | Phase 8 — new chemistries |
| [`phase-8-slice-a-lto.md`](phase-8-slice-a-lto.md) | Phase 8 slice A — one chemistry, and whether principle 10 survives it |
| [`phase-8-slice-b-lto-client.md`](phase-8-slice-b-lto-client.md) | Phase 8 slice B — wiring the LTO cell into the client, and teaching it |
| [`phase-8-slice-c-hysteresis.md`](phase-8-slice-c-hysteresis.md) | Phase 8, slice C — the hysteresis state, the OCV temperature correction, and NiMH |
| [`phase-8-slice-c-spike.md`](phase-8-slice-c-spike.md) | Phase 8, slice C — the spike, and what it decided |
| [`phase-8-slice-d-nimh-client.md`](phase-8-slice-d-nimh-client.md) | Phase 8 slice D — teaching the nickel cell, and closing the phase |
| [`phase-9-slice-a-spike.md`](phase-9-slice-a-spike.md) | Phase 9, slice A — the spike: does a many-particle LFP electrode give a plateau, and can the engine's solve carry it |
| [`phase-9-lfp-ensemble.md`](phase-9-lfp-ensemble.md) | Phase 9 — the plan for slices B–D: an LFP cell whose plateau and hysteresis come from its particles |
| [`phase-9-slice-b-ensemble.md`](phase-9-slice-b-ensemble.md) | Phase 9, slice B — the many-particle cell in the engine: the split inside the cell, its fallback, the 10 s sub-step, `N = 1` bit for bit |
| [`phase-9-slice-c-chemistry.md`](phase-9-slice-c-chemistry.md) | Phase 9, slice C — the LFP many-particle chemistry file, its PyBaMM golden, and the rest-gap and long-step criteria pinned on it |
| [`phase-9-slice-d-lesson.md`](phase-9-slice-d-lesson.md) | Phase 9, slice D — the many-particle cell taught: guided-path steps 35–37, the particle view; Phase 9 complete |
| [`phase-10-spike.md`](phase-10-spike.md) | Phase 10, the spike — four PyBaMM SEI growth laws on a shelf; why the roadmap's reaction-limited film could not give `sqrt(t)` fade |
| [`phase-10-sei.md`](phase-10-sei.md) | Phase 10 — the plan: an interstitial-diffusion SEI film on the `Spm`, its rate fitted to the WMG LG M50 calendar data; slice C (the film in the engine, v26), exit 5 (the WMG cells run in the engine) and slice D (the film on the `Dfn`, node by node, v27) in its last addenda |
| [`phase-10-slice-e-lesson.md`](phase-10-slice-e-lesson.md) | Phase 10, slice E — the film taught: guided-path steps 38–40 in a ninth chapter, one cell on a shelf for 365 days by the drawn curve and by the film; the speed slider to 10⁶× (held), marks re-armed on Load and Restart; Phase 10 complete |
| [`phase-10-slice-a-fit.md`](phase-10-slice-a-fit.md) | Phase 10, slice A — the film fitted to the WMG cells: right where, wrong when (the storage effect is front-loaded), resistance 15–25× too high; the owner's re-decision |
| [`phase-11-spike.md`](phase-11-spike.md) | Phase 11, the spike — the LG M50 circuit fitted to the DFN (10.3 → 4.0 mV RMS), why Chen2020 barely gets colder at pulse currents, which placeholders have any source at all, and the two pulse lessons a fitted circuit breaks; the owner's four decisions |
| [`phase-11-fitting.md`](phase-11-fitting.md) | Phase 11 — the plan: the LG M50 circuit fitted to the DFN, the cell's limits from LG's sheet, entropic heat and the electrolyte's cold in all three models (v28), and the placeholders nothing can fit held on a fixed list (nineteen, `lgm50_provenance.rs`); the owner's decisions and every slice's addendum; complete 2026-10-17, exit 5 closed on a recorded miss at the knee the owner accepted |
| [`phase-12-spike.md`](phase-12-spike.md) | Phase 12, the spike — does the LG M50 cell, charged cold in the porous models, ever put its graphite below lithium's potential, and does the engine agree with PyBaMM about when; A1 run: the porous models reach the plating line wherever the maker's limits say they should, the `Spm` late and small, and PyBaMM's plating law (OKane2022) plates on every charge at any rate constant; the owner chose plating only past the line, on the `Dfn` only; A3's prototype shows the solve survives it but the plating integral needs its own step-length treatment, and its control found a parallel `Dfn` pack that commits NaN at one-hour steps |
| [`phase-12-plating.md`](phase-12-plating.md) | Phase 12 — the plan: plating past 0 V vs lithium as a second reaction at each negative node of the `Dfn`, opt-in; the rate constant a placeholder sized against LG's sheet on the fine grid, a fixed dead share; its own step-length treatment with a bar set in advance, its heat booked against its own reaction; no PyBaMM reference for the law, so the exit checks the code against the law and says so; after `dfn-split-nan.md` |
| [`phase-12-slice-a-reference.md`](phase-12-slice-a-reference.md) | Phase 12 slice A — the plating law's reference and the size of its constant: `k = 4.8e-11` m/s on the fine grid, sized so the coldest charge LG's sheet allows (with its 4.2 V hold) plates 0.002 %; a modified PyBaMM DFN is the closed-loop reference; the hold is where cold plating happens; the allowed cold charge differs 15 % between the two models from a third of a millivolt |
| [`phase-12-slice-b-reaction.md`](phase-12-slice-b-reaction.md) | Phase 12 slice B — plating as a second reaction at each negative node of the `Dfn`, opt-in (`AgingConfig::plating`), v29: plating off bit-identical; a plating cell's step marched in 5 s sub-steps with the whole step's tangent carried by a forward sensitivity (the plating integral within 0.4 % at any step; a straight-line quadrature refused); exits 1, 2, 4, 6 pass; a cold voltage hold at long steps under-books by its own current profile; the mismatched pair's one-hour hold is the split's; slice A's open-loop instrument read a negative electrolyte raw (fixed) |
| [`phase-12-slice-c-health.md`](phase-12-slice-c-health.md) | Phase 12 slice C — what plating does to a reaction cell: dead lithium read off the electrodes as capacity (once), reversible metal counted as stored charge, `PLATING_RISK` = lithium plated this step, no threshold fade, resistance grown with the dead share, the dendrite short per dead amp-hour on a new placeholder (owner decision), v30; a 4.3 mV, one-minute stripping step after a cold constant-current leg (predicted under 2 mV); found: a cold 4.2 V hold leaves the `Dfn` unable to converge the next discharge |
| [`phase-12-slice-d-lesson.md`](phase-12-slice-d-lesson.md) | Phase 12 slice D — PHASE 12 COMPLETE: plating taught, guided-path steps 41–44 in a tenth chapter, the threshold against the reaction at 0 °C and −10 °C, a gentle charge nearly free, the reversible metal stripping back on the rest; a `plated` readout on the wire (`WASM_API_VERSION` 11), the fine grid written into four scenario files, `Tie::Celsius` |
| [`dfn-cold-hold.md`](dfn-cold-hold.md) | A cold 4.2 V hold, and the `Dfn` discharge after it — the surface clamp freezes a full negative node's exchange current, the hold creeps it past full, the discharge stalls on the clamp's kink; a taper to zero at full fixed the coarse grid only and moved the overcharge tests (withdrawn, patch beside the note); the owner chose a lesson without the hold. **Fixed 2026-12-23** by Phase 13 slice C |
| [`dfn-hold-past-edge.md`](dfn-hold-past-edge.md) | A `Dfn` cell past its edge under a held demand — Phase 12's exit 5 was not the split: a one-hour charge left both cells past the range a held probe is kept in, every probe was pinned to its edge, and the hold stalled; a held probe's range now takes zero in, the pack's rule, and exit 5 converges; one already-broken run (cells overcharged by an unconverged charge step) escalates further, accepted by the owner |
| [`plating-hold-pieces.md`](plating-hold-pieces.md) | A voltage hold on a plating pack, cut into pieces — one pack current per long step could not taper, and a cold hold under-booked plating 29 % at 15 min; the pack now runs such a step as whole 5 s steps, reporting states from the last piece and rates as their mean; the hold leg within 0.10 % at any step; the one-hour pair's first hold hour is flagged by its cells' own solves after the overfill (accepted by the owner) |
| [`plating-unconverged-runaway.md`](plating-unconverged-runaway.md) | A failed plating solve may not pile up plated lithium — a rest after a cold fast charge on the fine grid does not converge (on a threshold cell too), and a reaction cell booked the plating its unsettled field implied, to infinity and NaN within a minute; a sub-step the reaction cannot be solved on is now solved without it, still flagged; found by Phase 12 slice D, fixed first by the owner's decision |
| [`dfn-fine-grid.md`](dfn-fine-grid.md) | The `Dfn`'s opt-in fine grid after Phase 11: the 25 °C 3C golden regenerated converged across the cell (bars set before the run), the fine grid as a toggle with a note in the client, and the 3C lesson saying which grid it is on |
| [`phase-13-spike.md`](phase-13-spike.md) | Phase 13, the spike — a census of the porous models charged on past full with the BMS off: every one stores lithium its particles cannot hold (a negative to 1.8 of `c_max`, a positive below empty), the space between full and the particles' limits is real and already right, LFP's positive is empty at full, the `Dfn`'s plating reaction is an outlet on the negative only, and ignition is decided by the artifact; no PyBaMM reference; the owner chose gross overcharge only, named reactions, the cold hold as a last slice, `Spm` first |
| [`phase-13-past-full.md`](phase-13-past-full.md) | Phase 13 — the plan: at a full negative or an empty positive the particle carries no more (`porous-reversal.md` mirrored), the rest goes to lithium deposition (Phase 12's law; only at the edge on cells without the reaction) and electrolyte oxidation (Tafel, exactly zero below its onset), the oxidation's cation counted with lithium's because the salt holds 0.14 A·h, its work booked as heat; `[spm.overcharge]` placeholders with sizing rules; slices `Spm`, many-particle, `Dfn`, the cold hold; slice A's predictions registered; the owner chose edge-only deposition, placeholders, and a lesson slice E. **Slice A built (v31) and scored** in its addendum: seven of eight met, the early past-full warning kept by the owner, cost missed (+7–10 %, trimmed to +2 % on 2026-12-23), an overcharged cell discharging itself through the oxidation at rest |
| [`phase-13-slice-b-ensemble.md`](phase-13-slice-b-ensemble.md) | Phase 13 slice B — the many-particle cell past full (v32): each positive particle held at its own edge, the rest to its neighbours and then the electrolyte, re-divided every sub-step; one particle still the `Spm` bit for bit; the ledger closes to 0.006 J of 20 kJ. **Built and scored**: nine of eleven met; an LFP overcharge ignites at 5C and not at 1C or 3C, and the particles reach their edges together |
| [`phase-13-slice-c-dfn.md`](phase-13-slice-c-dfn.md) | Phase 13 slice C — the `Dfn` past full (v33): each node held at its own edge inside the one solve, the rest deposited or oxidised there; near an edge the reaction row is solved for the potential, which also fixes the cold hold; a film can no longer take lithium its node does not hold. **Built and scored**: ten of eleven met; metal is left at the separator after a 3C overcharge, and a charging step costs about 3 % |

## Engine physics slices

Changes to what `sim-core` computes. Every one names the snapshot version it cost, if any.

| file | what it records |
| --- | --- |
| [`charge-acceptance.md`](charge-acceptance.md) | Charge acceptance: the third mechanism, and what a dome costs the signal |
| [`dfn-aging-gap.md`](dfn-aging-gap.md) | The DFN's aging gap: a rule implemented for three commits and verified by none |
| [`dfn-end-of-step-heat.md`](dfn-end-of-step-heat.md) | The porous-electrode cell's heat at a long step — read at the end of the step |
| [`dfn-long-step-holds.md`](dfn-long-step-holds.md) | The porous-electrode cell held at a voltage or a power over a long step |
| [`dfn-split-nan.md`](dfn-split-nan.md) | A failed `Dfn` split must not commit NaN: a 1S2P `Dfn` pack with one cell at 0.9, charged at 1C per cell in one-hour steps, wrote NaN into its cells' state and never recovered — and 32 of a 100-run sweep did, mostly discharges past empty. Fixed by a floor on the `Dfn`'s past-the-edge slope and a damped split under current and rest demands (0 non-finite runs; 11 still blow up finitely past the edges, all broken before); a "best pass" fallback built first and refused on the sweep (complete, ahead of Phase 12) |
| [`diffusion-overpotential.md`](diffusion-overpotential.md) | A diffusion overpotential for lead-acid — can the ECM carry Peukert at all? |
| [`end-of-step-split.md`](end-of-step-split.md) | The split a long step can survive — end-of-step sources for the equivalent circuit |
| [`energy-hole.md`](energy-hole.md) | The energy hole: charge that vanishes at the clamp, and charge that appears |
| [`hysteresis-width-over-soc.md`](hysteresis-width-over-soc.md) | A hysteresis loop that is not the same width everywhere |
| [`low-clamp-reversal.md`](low-clamp-reversal.md) | The low clamp closed: a reversal branch below empty |
| [`low-clamp-solve-side.md`](low-clamp-solve-side.md) | The low clamp: a solve-side fix that was priced, measured, and does not work |
| [`plating-absence.md`](plating-absence.md) | A cell that does not plate can say so |
| [`per-cell-current.md`](per-cell-current.md) | The current each cell actually took — the parallel split, put on the wire for no snapshot bump |
| [`runaway-inside-a-coarse-step.md`](runaway-inside-a-coarse-step.md) | Ignition inside the step — thermal runaway at fast-forward `dt` |
| [`rc-resistance-growth.md`](rc-resistance-growth.md) | Aging grows the RC resistances too — the spec was right and the code was not |
| [`reversal-damage.md`](reversal-damage.md) | Over-discharge that leaves a mark |
| [`spm-end-of-step.md`](spm-end-of-step.md) | The single-particle cell at a long step — its curve read at the end of the step |
| [`spm-pack-window.md`](spm-pack-window.md) | The pack's damped search scored on the next pass's step: a range for the single-particle cell, and unmet powers landing on their maximum |
| [`dfn-electrolyte-limit.md`](dfn-electrolyte-limit.md) | The `Dfn` past its rate limit: only ever past the 2.5 V cut-off; a pinched positive electrode, not a singular electrolyte equation (the logarithm plan struck); a solve keeping every surface in range built and refused — it loses the current's lithium instead; `SURFACE_OUT_OF_RANGE` shipped, changing no value, raised by the `Spm` too on a charge past full — bounded by `[0, c_max]`, not the clamp margin the `Spm` sits on by design past empty |
| [`porous-reversal.md`](porous-reversal.md) | Both porous models past empty: the `Spm`'s reversal at its surface or bulk edge with a deficit it pays back (v22), the `Dfn`'s at its bulk edge continued by its kinetics at empty (v23), per-channel heat, and a bracketed settle for a parallel split the pass loop cannot settle; the `Dfn`'s electrolyte limit spiked and recorded, not built |
| [`step-mean-heat.md`](step-mean-heat.md) | The heat a step really generated — the step-mean overpotential |
| [`surface-vs-bulk.md`](surface-vs-bulk.md) | Surface vs bulk: the gradient an equivalent circuit cannot have |
| [`thermal-implicit-integrator.md`](thermal-implicit-integrator.md) | The thermal integrator above the cap — backward Euler where explicit Euler diverges |

## Solver, demands and protection

The pack solve, the demand window, and the BMS comparators.

| file | what it records |
| --- | --- |
| [`balancing-chatter.md`](balancing-chatter.md) | Balancing chatter: the last bandless comparator, and a band sized by a different rule |
| [`cc-cv.md`](cc-cv.md) | CC-CV: the other half of the demand story, and the leg LFP does not have |
| [`model-based-estimator.md`](model-based-estimator.md) | A Kalman-filter SOC estimator (H7): fast where the model is right, confidently wrong on LFP where it is not |
| [`operating-point-window.md`](operating-point-window.md) | The client naming a current did not know where it was going either |
| [`power-operating-point.md`](power-operating-point.md) | A power demand never says where it landed |
| [`protection-chatter.md`](protection-chatter.md) | Protection chatter: a comparator that oscillated, and the band that is not the one you would size |
| [`protection-escalation.md`](protection-escalation.md) | Protection escalation: the clamp that cannot reach a short, and the contactor that can |
| [`voltage-target-blowup.md`](voltage-target-blowup.md) | The solver blowing up on a voltage target outside a cell's range |

## Chemistry and parameter files

Slices that were meant to be data-only, and what they found about principle 10.

| file | what it records |
| --- | --- |
| [`lead-acid-data-only.md`](lead-acid-data-only.md) | Lead-acid as data alone — how far does it get? |
| [`sodium-ion-chemistry.md`](sodium-ion-chemistry.md) | A seventh chemistry — sodium-ion, fitted from published measurements |

## Scenarios and the browser client

What a reader can reach, and how the page shows it.

| file | what it records |
| --- | --- |
| [`carrier-diagram.md`](carrier-diagram.md) | The carrier diagram: what moves inside the cell, drawn from the engine's state, with the chemistry's `[diagram]` table behind it |
| [`client-redraw.md`](client-redraw.md) | The client's redraw: paint on change, fold to the pixel, one cursor across six panels — and what is left |
| [`cross-platform-math.md`](cross-platform-math.md) | Do the browser and the server compute the same trajectory? — H5: not to the last bit, until every transcendental went through `libm`; the RC-decay reuse; the parity tool |
| [`dfn-scenario.md`](dfn-scenario.md) | The DFN scenario: a rate at which the particle model stops knowing the cell is dying |
| [`lead-acid-client.md`](lead-acid-client.md) | The lead-acid client slice: a cell that is not empty, and will not give you the rest |
| [`path-chapters.md`](path-chapters.md) | The guided path in chapters: headings over the existing order, a jump menu that always rebuilds the pack — the owner's answer to the path-shape question |
| [`reversal-damage-ui.md`](reversal-damage-ui.md) | The damage, shown to a reader — and four count claims that had already drifted |
| [`reversal-ui.md`](reversal-ui.md) | Over-discharge, made visible — and four lessons that still described the old engine |
| [`scenario-catalog.md`](scenario-catalog.md) | The scenario catalogue, and the two scenarios nobody could load |
| [`spm-scenario.md`](spm-scenario.md) | The SPM scenario: a pulse train, and the two non-linearities that point opposite ways |
| [`ui-bms-view.md`](ui-bms-view.md) | UI / pedagogy — truth beside belief |
| [`ui-explanatory-path.md`](ui-explanatory-path.md) | UI / pedagogy — the explanatory path |
| [`ui-pedagogy.md`](ui-pedagogy.md) | UI / pedagogy — making the engine's own capabilities visible |

## Performance

Measurements of `Pack::step`, the instrument that takes them, and the rule for trusting one.

| file | what it records |
| --- | --- |
| [`cell-size.md`](cell-size.md) | `Cell` is 264 bytes and the recorded hypothesis is stale |
| [`ocv-segment-hint.md`](ocv-segment-hint.md) | The OCV segment hint — and the 8 % that was 27 % |
| [`pack-step-allocations.md`](pack-step-allocations.md) | The per-step allocations, removed — and counted rather than timed |
| [`pack-step-perf.md`](pack-step-perf.md) | `Pack::step` performance — four items landed; budget now marginal |

## Guided-path verification (`path-*`)

One continuous arc of bookkeeping over the lesson prose: claims, arms, the ledger that ties every numeral in a step to a measurement, and the digits rule. Internal to the client; the few engine findings in it are listed in `docs/ROADMAP.md`.

| file | what it records |
| --- | --- |
| [`path-accounting.md`](path-accounting.md) | The numbers in a claimed sentence that no claim was about |
| [`path-ambient-arm.md`](path-ambient-arm.md) | The ambient slider, and an equality asserted by two pins |
| [`path-arms.md`](path-arms.md) | The buttons the reader is told to press |
| [`path-article-shape.md`](path-article-shape.md) | The number English spells without a numeral |
| [`path-buttons.md`](path-buttons.md) | Step 18's two-button repair, measured |
| [`path-charge-legs.md`](path-charge-legs.md) | The charge legs: the half of two steps nothing could measure |
| [`path-claims.md`](path-claims.md) | The guided path's numbers, asserted by a test |
| [`path-derived-arm.md`](path-derived-arm.md) | The last accounting arm, and the deadlock it was half of |
| [`path-digits-rule.md`](path-digits-rule.md) | The digits rule |
| [`path-display.md`](path-display.md) | The panel's own numbers: closing the formatter gap |
| [`path-estimator-gap.md`](path-estimator-gap.md) | The estimator gap, measured — and the first number this path spells in letters |
| [`path-instant-tagged-readings.md`](path-instant-tagged-readings.md) | Eight voltages under one name, and the step that could not quote any of them |
| [`path-ledger-bare-curve.md`](path-ledger-bare-curve.md) | The first step, ledgered — and a note that had outlived its reason |
| [`path-ledger-dfn-step.md`](path-ledger-dfn-step.md) | The dense DFN step, scanned whole, and the five numbers that left the page |
| [`path-ledger-fifth-step.md`](path-ledger-fifth-step.md) | The fifth ledgered step, and the two sentences it rewrote |
| [`path-ledger-fourth-step.md`](path-ledger-fourth-step.md) | The fourth ledgered step, and the four arms it cost |
| [`path-ledger-idle-step.md`](path-ledger-idle-step.md) | The step where nothing happens, ledgered — and a number that was true of a run nobody makes |
| [`path-ledger-last-two-steps.md`](path-ledger-last-two-steps.md) | The last two lead-acid steps, scanned whole |
| [`path-ledger-leg-that-is-not-there.md`](path-ledger-leg-that-is-not-there.md) | The charge with no second leg, ledgered — and the third of the drop nobody had named |
| [`path-ledger-one-step-that-got-through.md`](path-ledger-one-step-that-got-through.md) | The step that is about its own step length, ledgered |
| [`path-ledger-particle-step.md`](path-ledger-particle-step.md) | The particle step, scanned whole, and two fences that were refusing the wrong thing |
| [`path-ledger-past-empty.md`](path-ledger-past-empty.md) | The step past empty, ledgered — and a hole three documents kept open that was never there |
| [`path-ledger-protection-off.md`](path-ledger-protection-off.md) | The step with nothing watching, ledgered — and a note that was wrong about its own subject |
| [`path-ledger-scenario-arm.md`](path-ledger-scenario-arm.md) | The ledger, built for the three steps that needed no measurement |
| [`path-ledger-sixth-step.md`](path-ledger-sixth-step.md) | The sixth ledgered step, and the last arm of the taxonomy |
| [`path-ledger-spm-step.md`](path-ledger-spm-step.md) | The half of the pair that looks fine, ledgered — and the neighbour that made it cheap |
| [`path-ledger-the-gradient.md`](path-ledger-the-gradient.md) | The last step, ledgered — and a diffusion time nobody had divided |
| [`path-ledger-third-cell-step.md`](path-ledger-third-cell-step.md) | The second step, ledgered |
| [`path-ledger-three-times.md`](path-ledger-three-times.md) | The step that quotes its neighbours — and a ratio two rounded figures got wrong |
| [`path-ledger-two-legs-step.md`](path-ledger-two-legs-step.md) | The charge, ledgered — and a sentence that counted the path wrong |
| [`path-ledger-weaker-short.md`](path-ledger-weaker-short.md) | The weaker short, ledgered — and three numbers that had to move |
| [`path-ledger-what-it-cost.md`](path-ledger-what-it-cost.md) | The step with a control arm, ledgered |
| [`path-ledger-what-protection-costs.md`](path-ledger-what-protection-costs.md) | The eleventh lesson, ledgered |
| [`path-numbers.md`](path-numbers.md) | The guided path's numbers, measured |
| [`path-probe-row.md`](path-probe-row.md) | The zero-length probe row |
| [`path-prose-ledger.md`](path-prose-ledger.md) | The fourteen steps nothing was checking, measured |
| [`path-prose-value-tie.md`](path-prose-value-tie.md) | The sentence's number and the engine's, joined |
| [`path-self-counts.md`](path-self-counts.md) | The file's account of itself |
| [`path-self-description-sweep.md`](path-self-description-sweep.md) | Four counts about these files were wrong, and all four were spelled in letters |
| [`path-sensor-quantity.md`](path-sensor-quantity.md) | The first claim that reads a sensor |
| [`path-setting-arm.md`](path-setting-arm.md) | A step length is a number too, and the numbers nobody was guarding |
| [`path-third-cell.md`](path-third-cell.md) | The third cell, reachable |
| [`path-tolerance-rule.md`](path-tolerance-rule.md) | The tolerance rule, enforced instead of written down |
| [`path-twin-arm.md`](path-twin-arm.md) | The arm that walks next door, and the three numbers it brought back |
| [`path-uniqueness-rule.md`](path-uniqueness-rule.md) | The uniqueness rule |
| [`path-untouched-steps.md`](path-untouched-steps.md) | The five steps nothing was about |
| [`path-wedge.md`](path-wedge.md) | The guided path's last step, and a freeze nobody has attributed |
| [`path-wider-loop-step.md`](path-wider-loop-step.md) | The lesson for a loop that is not one width |
| [`path-gauge-filter-steps.md`](path-gauge-filter-steps.md) | The lesson for the model-based gauge (H7): fifteen points wrong under load, and sure of it at rest |
| [`path-word-batch-five.md`](path-word-batch-five.md) | Word batch five — the millivolt, and the amp that was never about the word |
| [`path-word-batch-four.md`](path-word-batch-four.md) | The unit that was left out on purpose, and the two lessons it was holding |
| [`path-word-batch-three.md`](path-word-batch-three.md) | The third batch of word-scanned steps |
| [`path-word-batch-two.md`](path-word-batch-two.md) | The second batch of word-scanned steps |
| [`path-word-numerals.md`](path-word-numerals.md) | Word numerals in the ledger |
| [`path-word-still-in-there.md`](path-word-still-in-there.md) | The step that is nothing but hours |

## Adding one

Name it for the thing, not the phase (`protection-chatter.md`, not `phase-2-fix-3.md`),
unless it *is* a phase or a slice of one. Register predictions before the engine runs and
never edit them afterwards — score them. Record the perturbation table by naming which
tests reddened, not just that the exit code moved. End with what is still open, and add
the file to the table above.

