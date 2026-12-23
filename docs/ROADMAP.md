# Roadmap — the scientific hurdles, and the phases after 8

Phases 0–12 are complete; each is pinned by a committed test (see the README's status
table). A hundred and forty design notes under `docs/plans/` record what each slice measured,
built, and deliberately did not build, and most of them end with a list of what is still
open. This file reads across all of them and puts those lists in one place, ranked by how
much they limit what the engine can honestly claim, with what each would cost. It was
assembled on 2026-09-02 from the notes as they stood then; a note's own "Still open"
section is the authority where they disagree, and an item here should be struck through
here when the note that closes it lands.

The standing rules from `CLAUDE.md` apply to everything below: chemistry is data, no
unlabeled constant ships, snapshot layout changes cost a version bump with a pair test,
predictions are registered before a run, and a phase is done when its exit criterion's
test passes — not when the list of interesting things runs out.

---

## 1. Where the engine stands

Four cell models behind one API (`Ecm`, `Spm`, `Dfn`, and since Phase 9 slice B the
many-particle `SpmEnsemble`), eight chemistries, a thermal
network, a sensor-limited BMS, four capacity-fade mechanisms with matching resistance
growth, a fault queue, emergent plating and runaway, snapshots at `SNAPSHOT_VERSION` 30,
and four clients (server, browser, Godot, an example script). Against grid-converged
PyBaMM references the SPM tracks to 2–7 mV over a discharge and the DFN to 5.8 mV at 1 C.

What the engine cannot yet honestly claim is the shorter list, and it is the subject of
this file.

---

## 2. Open scientific hurdles, ranked

Each entry: what is missing, why it matters, the evidence in the notes, a proposed
approach, and the cost. **Rank is by how much the gap limits a claim the project wants to
make**, not by effort.

### H1. LFP has no porous-electrode model, and it is the teaching chemistry

**Status 2026-10-08: Phase 9 is complete, and most of this is closed.** LFP now has a
many-particle cell (`SpmEnsemble`), a chemistry file for it and a guided-path lesson. What stays
open is listed at the end of this entry and in `phase-9-lfp-ensemble.md` §"What this phase does
not close".

**Gap.** `[spm]` and `[dfn]` are NMC-only by decision: lithium iron phosphate intercalates
through a moving phase boundary, and a single particle with Fickian diffusion is the wrong
physics for its flat plateau (`phase-6-porous-electrodes.md`, README "`[spm]` and `[dfn]`
are NMC-only on purpose"). So the chemistry the guided path opens with, and the one whose
flat curve every estimator lesson turns on, can only ever be run through an equivalent
circuit here. The plateau, the voltage hysteresis, the path dependence of its OCV and the
rate dependence of its knee are all fitted, never produced.

**Approach.** A fourth `CellModel` variant rather than a parameter set: a **multi-particle
single-particle model** — an ensemble of `N` particles per electrode sharing one electrolyte
node, each with its own radius drawn from the seeded RNG, and a **non-monotone
(double-well) open-circuit potential** for the phase-separating electrode. That is the
minimal model in which the plateau *emerges*: particles fill one at a time (the mosaic
picture), the ensemble OCV is flat while individual particles sit on either side of the
spinodal, and charge/discharge branches separate. It reuses `spm.rs` (radial diffusion,
Butler–Volmer, the exact-bits tests) and the pack's nonlinear solve; what is new is the
per-particle bookkeeping, the OCP shape, and a stability treatment of the spinodal region
(a regularised OCP or a small intra-particle mixing term, chosen by measurement). A
shrinking-core model is the cheaper alternative and reproduces the plateau but not the
hysteresis; a phase-field (Cahn–Hilliard) particle reproduces everything and costs a PDE
per particle, which the 141× DFN already shows is too slow for a pack.

**Reference.** PyBaMM's `Prada2013` LFP set gives a DFN with a *fitted monotone* OCP, so a
golden pipeline exists for the rate behaviour but not for the phase separation. The
phase-separation claims (plateau flatness, GITT relaxation, branch separation at rest)
need a literature reference stated with its tolerance, or they stay qualitative and the
lesson is written about a number the model does produce.

**Cost.** A phase (proposed as **Phase 9**, §3). `CellModel` gains a variant (snapshot bump;
enum dispatch is designed for this). `[spm]` for LFP needs extracted parameters with the
OCP replaced — a `tools/reference/` extension. Per-cell cost lands between SPM and DFN.

**Spiked 2026-10-06 (`phase-9-slice-a-spike.md`), and the approach above does not deliver
at the published constant.** Particles of different sizes do fill one at a time, and with
20 shells per particle the solve has an answer throughout (at the default 10 the
half-shell surface read folds while a particle transforms). But with the published
interaction strength (Bai 2011, 0.183 eV) each transforming particle drags the voltage
through most of its own 182 mV hump — 20 particles give a 168 mV span over 20–80 %, 100
give 48 mV — and the charge/discharge gap at rest is exactly zero, against the 20 mV
measured (Dreyer 2010). The split also needs a continuity rule there: almost every
particle's end-of-step curve rises somewhere in the range a step allows. An interaction
strength fitted to that 20 mV runs cleanly with the engine's solve at real-time steps and
20 particles (7 mV plateau, 15 mV rest gap that depends on the direction of arrival, ~15 s
sub-steps for fast-forward), but the gap is then capped by the fitted constant. **Decided
2026-10-06 by the owner: build on the fitted constant.** That closes the plateau emerging
from particles filling one at a time, and a rest gap that exists and depends on which way
the cell arrived. It does not close the gap's size — capped by the fitted constant — nor the
rate dependence of the knee, which was not measured.

**Slice C (2026-10-08) ships the chemistry** (`lfp_26650_prada2013.toml`,
`phase-9-slice-c-chemistry.md`): the `[spm]` extracted from Prada2013 with the regular-solution
potential on the positive electrode; C/20 sits +9.5…+9.8 mV above PyBaMM's SPM over 20–80 %
across 20 seeds. Over 20 seeds the room-temperature rest gap is 19.64 mV on 16, 18.43 on 3
and **14.14 mV on one** — below the 18–20 mV the plan's criterion states for its four seeds
(which all read 19.64) — each set by how many particles end full, as in the cold. So a
single room-temperature number is also one draw, just a likelier one.

**Slice D (2026-10-08) teaches it** (`phase-9-slice-d-lesson.md`): guided-path steps 35–37 on
eight scenario files that differ from each other only in direction, model, temperature or
seed, a `particles` readout row and a particle view in the cell diagram (`sim_wasm`
`WASM_API_VERSION` 9). The reader sees a half-charged electrode as some particles full and the
rest empty, a 19.6 mV rest gap that the equivalent circuit on the same file does not have, and
in the cold two seeds giving two gaps. **What H1 leaves open:** the gap's size at 298 K is capped
by the fitted interaction strength, the knee's rate dependence was not measured, there is no
external reference for phase separation, and a pack of these cells is not guaranteed its
solve at steps above 15 min (`CLAUDE.md`, the pack solve).

### H2. Aging is semi-empirical on every model, and the porous models cannot age their pores

**Gap.** Calendar and cycle fade are `sqrt(t)` and throughput laws with placeholder
coefficients in every shipped file (`phase-3-aging-faults.md` §"no test asserts an
end-of-life number"). On `Spm`/`Dfn` aging is applied as the same multipliers on
capacity and resistance; nothing grows an SEI layer, consumes electrolyte, loses active
material by mechanism, or changes porosity (`phase-7-dfn.md` "DFN aging cannot age
porosity"; `dfn-aging-gap.md`). The RC and `R0` growth share one coefficient
(`rc-resistance-growth.md`), aging does not reach `[diffusion]`
(`diffusion-overpotential.md`), and `Telemetry::soh_resistance` is an `R0` ratio only.

**Why it matters.** "Model capacity fade with matching resistance growth" is a
non-negotiable principle, and today both are curves that were *drawn*, not consequences of
anything. A student who asks *why* a cell ages gets a coefficient.

**Approach.** An `AgingModel` enum beside `CellModel` — the semi-empirical law stays as one
variant, and a **physics-based SEI variant** is added for the porous models: a
reaction-limited or diffusion-limited SEI growth law (Single 2018 / the family PyBaMM ships
as `SEI: "reaction limited"` and `"solvent-diffusion limited"`) that consumes cyclable
lithium (LLI) and adds film resistance, so `sqrt(t)` calendar fade and the resistance rise
*fall out* rather than being coefficients. PyBaMM can generate goldens for exactly this,
which is what makes it buildable under the testing strategy. Loss of active material and
porosity change are second-order and should be scoped only after LLI validates.

**Cost.** A phase (proposed as **Phase 10**, §3). Aging state grows (snapshot bump). The
SEI parameters for LG M50 are published (OKane 2022 extends Chen 2020), so the extraction
script gains a section rather than a fit.

**Spiked 2026-10-09** (`phase-10-spike.md`), and two sentences above did not survive it. A
reaction-limited film grows **linearly** on a shelf; of PyBaMM's laws only the
interstitial-diffusion one gives `sqrt(t)` fade and a state-of-charge effect together, and the
owner chose it. And the "published" LG M50 SEI constants are PyBaMM's shared defaults (the
`OKane2022` set says it "does not claim to be representative"); with them the film takes
0.03 % of the lithium a year. **It is a fit, not an extraction**: the owner chose to fit the
rate to the WMG LG M50 calendar data. Plan: `phase-10-sei.md`.

**Still drawn after Phase 10:** cycle fade, reversal damage and **plating**. Plating is a
threshold (`plating::plating_risk`: below `t_plating_min_k`, above `plating_c_threshold`, a
fixed fade per amp-hour), so a cell at 0.499 C plates nothing and one at 0.501 C plates fully.
Proposed as **Phase 12** (§3, 2026-10-17): plating as a side reaction — on the `Dfn` only, by
the owner's decision after the spike; planned 2026-10-18 (`phase-12-plating.md`); **complete
2026-10-19**. What it leaves open: the threshold still runs on every other cell model, the reaction's
rate constant and dead share are placeholders, and a rest after a cold 2C or faster charge on the fine
grid does not converge (finite and flagged since `plating-unconverged-runaway.md`, not right).

### H3. Nearly every constant that is not extracted from PyBaMM is a labelled placeholder, and there is no fitting pipeline

**Gap.** `tools/reference/` generates goldens and *extracts* parameters; it never fits
(`phase-8-chemistries.md` "No fitting pipeline"). So: all `[aging]` coefficients in every
file; the ECM half of LG M50 (its `R0`/RC beside extracted `[spm]`/`[dfn]`); all three
`[reversal]` constants in every file; NiMH's `gamma`, RC split and derived `dU/dT`;
lead-acid's `[r0]` rise toward empty and a three-parameter `[diffusion]` fit against a
seven-point table with a degenerate valley; sodium-ion's plating gate. Entropic
coefficients (`docv_dt_v_per_k`) are absent on every lithium file, so the reversible heat
term — half the thermal physics — is off wherever it would matter most.

**Approach.** A `tools/reference/fit_ecm.py` that fits `R0(soc, T)` and the RC pairs to a
PyBaMM DFN pulse/relaxation set by least squares and prints a TOML block with the fit's
residual in its provenance; a `fit_entropic.py` that extracts `dU/dT` where a set publishes
it (Ai 2020 does for its cell; check OKane 2022 for LG M50) rather than inventing it; and a
rule that a placeholder may only be replaced by a number whose provenance names the fit
and its residual. **This turns the provenance rule from a labelling discipline into a
measurement discipline**, and it is the first slice that makes the LG M50 "same cell
through both models" comparison an honest one.

**Cost.** Python, no engine change, one file at a time; but every fitted number moves a
trajectory, and on LG M50 the ECM pulse-train lessons (steps 12–14) quote numbers that
would move with it. Budget the claims re-measurement into the slice.

**LG M50 done (Phase 11, 2026-10-15; `phase-11-fitting.md`).** Its circuit is fitted to the DFN
(`fit_ecm.py`, residuals per temperature in the provenance), its `[cell]` limits and mass are
cited from LG's sheet, and it carries ORegan2022's entropy tables in all three models, with the
potential's temperature shift and the electrolyte's cold. Its remaining placeholders (19:
cycle fade, reversal, runaway, plating, the film's starting thickness, the drawn calendar
curve, and `r_growth_per_capacity_loss`, which the WMG cells bound but cannot fit) are a fixed
list `lgm50_provenance.rs` holds. **Still open under H3:** every other file — the `[aging]` and
`[reversal]` constants everywhere, NiMH's `gamma`, RC split and `dU/dT`, lead-acid's `[r0]` and
`[diffusion]` refit (Phase 11's deferred slice), sodium-ion's plating gate, and entropic
coefficients on the other lithium files.

### H4. Charge acceptance is one number, and the knee it competes with was placed by hand

**Gap.** `[charge_acceptance]` (`charge-acceptance.md`, `SNAPSHOT_VERSION` 21) is a linear
taper with one onset, stated at one rate and one temperature. Real oxygen evolution is a
kinetic competition: acceptance falls earlier at higher current and when hot. And the
slice's finding is that the taper and the file's hand-placed OCV knee are *not
independent*: the knee stood in for the oxygen-evolution overpotential, and the −ΔV signal
at the charger's instant is decided by how the two are sized against each other. The
shipped onset is bounded by measurement (a wider taper erases the signal; a narrower one
is the corner again) but it is a placeholder.

**Approach.** Replace the knee-plus-taper with the thing they stand in for: an explicit
**oxygen-evolution overpotential** on the positive electrode — a Butler–Volmer side
reaction whose exchange current has an Arrhenius temperature dependence, so the peak's
height, its rate dependence and its temperature coefficient all follow from three cited
numbers instead of from a table's last segment. That is the model NiCd needs too, and
NiCd is "nearly free" once it exists (`phase-8-chemistries.md` names it and deliberately
does not schedule it).

**Cost.** One slice; a snapshot bump only if the side reaction carries state (it need not).
The lesson numbers in steps 27–28 move again.

### ~~H5. Cross-platform determinism is not promised, and the browser and the server may already disagree~~ — **CLOSED** for native Windows and wasm

**Gap.** `CLAUDE.md` promises same-binary determinism and explicitly not bit-exactness
across platforms, because `exp`, `ln` and `powf` come from the platform's libm. The
consequence nobody has measured: the wasm build and the native server are *different
binaries with different libm implementations*, so the guided path in the tab and the same
scenario over the socket may not produce identical trajectories, and the committed
trajectory instrument was declined as a repo test on exactly this ground
(`phase-6-porous-electrodes.md` "Committing the PyBaMM trajectory baseline").

**Approach.** Route every transcendental call in `sim-core` through one `math` module
backed by a pure-Rust implementation (the `libm` crate, which is what wasm32 already
compiles against). Then bit-exactness *is* claimable across native and wasm, the
trajectory instrument can be committed as a test, and "snapshot in the browser, restore
on the server" becomes a promise. Measure first: count the call sites, price the
`exp`/`powf` cost on the 100S10P bench, and expect the goldens to move by ULPs and need
re-pinning under a declared numerical change (the precedent is `pack-step-perf.md`'s
refusal of multiply-by-reciprocal: this is the same class of change, taken deliberately).

**Cost.** Small in code, large in re-pinned exact-bit tests; one slice with a perturbation
table.

**Measured 2026-10-06** (`cross-platform-math.md`): they do disagree — 33 of 54 runs part
in the last bit — but every field stays within ~10⁻¹⁴ of its value, and the RNG state and
all 184 flag transitions are identical. The `libm` crate matches wasm's maths bit for
bit, and routing the 24 calls through it makes all 54 runs, and a snapshot handed either
way, agree exactly. The re-pinning cost above was **wrong**: no test moved. Its cost read
5–6 % of the native step on a saturated box (a quiet-box reading is owed), probably most
of it a per-cell RC decay the pack already computes.

**Closed 2026-10-06, on the owner's choice of "the reuse first, then `libm`".** Each cell
now takes the pack's RC decay (13–15 % off the step, bit for bit), and every
transcendental in `sim-core` goes through `crate::math` on `libm`, pinned exactly and
enforced by a clippy `disallowed-methods` list. The two builds now compile the same source
for those functions, so the native build moved to the wasm build's bits — the browser did
not move at all — and `tools/wasm-parity/parity.mjs` checks every scenario plus a
snapshot handoff against the built `web/pkg`: 108 of 108. No test moved and no snapshot
bump. What stays open: other targets (Linux, macOS) are unmeasured, and the trajectory
instrument the Phase 6 note declined could now come in — as a parity check, not as a
committed baseline, since `cargo test` cannot see wasm.

### ~~H6. Thermal integration stops being valid above a 1.7-hour step, which the aging fast-forward exceeds~~ — **CLOSED**

**Gap.** The thermal network is explicit Euler with sub-stepping, and the sub-step cap
binds above `dt ≈ 1.7 h` (`phase-2-thermal-bms.md`). Months-long aging fast-forward is a
stated use of the engine.

**Approach.** The network is linear in `T` over a step (conductances and `h·A` fixed,
`Q_gen` piecewise constant), so the exact update is a matrix exponential — or, cheaper and
unconditionally stable, backward Euler with one banded solve per step, the same shape as
the SPM's radial solver. "Raise an integrator, not the cap", as the note says.

**Cost.** One slice in `thermal.rs`; no snapshot change; every thermal trajectory moves by
integration error, so the goldens that assert on temperature need their tolerances
re-derived rather than loosened.

**Closed 2026-09-08 by `docs/plans/thermal-implicit-integrator.md`**, which took the
backward-Euler option and refused the "replace the integrator" framing on measurement: the
implicit path is gated to the `dt` where the explicit one runs out of work budget, so the
ordinary path keeps its bits and its performance and **no thermal trajectory moved at
all** — the cost sentence above was wrong about its own price. Two corrections the slice
measured: the cap binding is not the `dt` at which explicit Euler diverges (a factor of
~2.6 separates them, so there is a band above the gate where the old path was merely
inaccurate), and nothing in the tree ever reached either — every aging fast-forward in the
repo is isothermal. What a coarse `dt` still costs is *not* the integrator, and of the two
things it does cost, one is now closed as well. **Runaway ignition lagging a whole step was
closed on 2026-09-08 by `docs/plans/runaway-inside-a-coarse-step.md`**: above the same gate
the ignition test is re-evaluated between sub-steps, stretches with no live reaction go to
the linear integrator, and the reacting sub-step drops a stability bound it no longer needs
— so a live `[safety]` section and a day-long `dt` now belong in the same run. That slice
also **measured** the one still open: heat held constant across the step costs 6.6 K of a
20 K temperature rise on a fresh pack at a day-long `dt`, five orders larger than any
integration error either slice found. **That was closed on the physics side the same day
by `docs/plans/step-mean-heat.md`** — the network now integrates the exact step mean of the
RC overpotentials, the day-long comparison agrees to 1.5 mK with no warm-up, and unlike its
two predecessors this one is *ungated* and therefore reached: it moved ten guided-path
claims and two lessons' prose, which is the first time any of the three changed a number a
reader sees. What it deliberately did not move is `Telemetry::q_gen_w`; that half stays in
H10.

### ~~H7. The BMS can only coulomb-count, so it cannot teach what a real one does~~ — **CLOSED 2026-10-06** (engine and lesson)

**Closed in the engine** (`model-based-estimator.md`, v24): `EstimatorConfig::Ekf`, an
extended Kalman filter over an equivalent-circuit cell built from the chemistry's tables and
read at the probe temperature, predicting over exactly the interval its current was measured
over. Four scenario twins (`na_ion_gauge_filter`, `na_ion_gauge_low_filter`,
`lfp_gauge_filter`, `lfp_gauge_filter_weak_cell`). The measured story is not the one the
approach below predicted: the filter fixes a boot error on sodium-ion in half a minute and
then lands where the counter lands, because the hysteresis fools both the same way; on LFP
with an exact model it corrects, slowly; and on LFP with the cell's resistance 20 % off the
table it is the **worse** estimator — 15 points low under load, 6.7 low after an hour's
rest, with a self-reported sigma of 0.065 points (where it stops is the `[ocv]` table's
0.45 node, held there by the sensor offset; without the offset it creeps on, still six
points low after the hour). **The lesson landed the same day** as guided-path steps 33 and
34 (`path-gauge-filter-steps.md`): the wrong-model filter fifteen points low under load beside
the exact-model one still on its boot error, then still almost seven low after the rest while
the counter beats it. The filter's own uncertainty is stated in words, not shown — it is not on
the wire. **Both results ride on the filter's hand-picked `voltage_sigma_v`** (10 mV, a
placeholder): up to about three times that it only goes wrong later and ends the rest about
as far out, and at ten times it never goes far wrong and beats the counter. The steps say so
in words (`path-gauge-filter-steps.md`, "The headline rides on a hand-picked setting"). Still
open: a control on the page for that setting, and a lesson on choosing it. What follows is
the entry as written.


**Gap.** The estimator is coulomb counting on an imperfect sensor with an OCV correction at
rest (`bms.rs`). That is enough to show drift and hysteresis bias — and the lessons do —
but every production BMS closes the loop with a model-based observer, and the repo has
nothing to show *why* that helps or where it fails (LFP's flat curve makes the observer's
gain small mid-range; hysteresis fools it in a different way than it fools the rest read).

**Approach.** An `Estimator` enum in `bms.rs`: `CoulombCount` (today) and an `Ekf` over a
1-RC ECM the BMS *owns* — a copy of the chemistry's tables, not the engine's cell state,
so principle 8 holds. Its covariance is state (snapshot bump). The lesson is the estimate
converging where coulomb counting drifts, and diverging on the sodium-ion cell's hysteresis
where the rest-OCV gate refused to correct.

**Cost.** One slice; the BMS tests gain a control arm per estimator.

### H8. The pack solve has four open soft spots

* ~~**An `Spm` pack diverges at a long step**~~ — **closed 2026-09-23**
  (`spm-end-of-step.md`): the `Spm`'s curve is now its end-of-step one, and the solve's
  first pass starts from it. What that slice left open is the next bullet.
* ~~**An `Spm` has no physics past empty**~~ — **closed 2026-10-05**
  (`porous-reversal.md`, v22): past the current that takes a particle's surface or bulk to
  empty over the step the particle carries no more, and the rest goes down the chemistry's
  `[reversal]` ramp into a deficit of its own, repaid by a charge and, once the surface has
  room, by the particle's lithium. Particles never hold impossible concentrations (the old
  engine reached −1.26 of a stoichiometry), a rested over-drained cell reads its floor
  (0.00 V, was 1.10), and the energy ledger closes linearly in `dt` (the old engine's was
  ~16 kJ out at any step length).
* ~~**No porous model has physics past FULL within a step.**~~ — **closed 2026-12-23** by Phase 13:
  the `Spm` (slice A, v31, `phase-13-past-full.md`), the many-particle cell (B, v32,
  `phase-13-slice-b-ensemble.md`) and the `Dfn` (C, v33, `phase-13-slice-c-dfn.md`) stop their
  particles at their edges and the rest deposits as metal or oxidises the electrolyte; what follows is
  the history. Once a step would drive a particle's
  surface past `c_max`, the clamp holds it at the edge and `V(i)` goes flat.
  `spm::current_window` states that range in closed form, and since 2026-09-30
  (`spm-pack-window.md`) the `Spm` also declares a range to the pack — that surface range
  intersected with the bulk range the `Dfn` uses, the chemistry's empty and full as edges —
  so a power or voltage demand's current is held to it: the unreachable 10 W hour that ran
  6.8 A and 372 K on its third hour (38 A and 900 K before that) now draws 0 A there, the
  cell empty and the step flagged. A **current** demand that drives a cell out there was
  solved on the flat curve until the reversal above; past full it still is. The `Dfn` has
  the same gap, found 2026-10-06 (`dfn-electrolyte-limit.md`): a charge driven on past the
  4.2 V ceiling puts a particle surface past full 220 s later at 3 C and twenty-four minutes
  later at 1 C. `SURFACE_OUT_OF_RANGE` now flags that state on both models (on the `Spm`
  nine and eighteen minutes past the ceiling at 3 C and 1 C); neither gives it physics.
  **Reached by an ordinary cold charge** (found 2026-10-18, `phase-12-slice-c-health.md`): 0 °C 1C
  to 4.2 V then held there to C/20 at 1 s steps puts a surface past full on 1413 of the hold's
  steps, and the C/2 discharge after it is unconverged on 1146 of its first 1200 steps (25 °C: none).
  A cold-charge lesson that ends with a hold, then discharges, runs on it. **Diagnosed** (`dfn-cold-hold.md`):
  the surface clamp freezes a full negative node's exchange current, the hold creeps it past full, and
  the discharge stalls on the clamp's kink at a residual floor (up to 4.4e-5 on the fine grid). A taper
  to zero at full fixed the coarse grid only and moved the overcharge tests; withdrawn; the owner chose a lesson without the hold (2026-10-18). **Fixed 2026-12-23** by Phase 13
  slice C: no hold step out of range and no unconverged discharge step.
  **Counted 2026-10-20** (`phase-13-spike.md`): pushed on past full at a constant current with the BMS
  off, every porous model stores lithium its particles cannot hold — a negative at 1.4–1.8 of `c_max`,
  a positive at −0.2 to −0.8 — and whether the cell then ignites is decided by that artifact. Phase 13,
  below; its slice A gives the `Spm` the physics (no shell outside `[0, c_max]`, the lithium book and
  the energy ledger closed, runaway at 1C and 3C by the oxidation's heat).
* **The SEI film on the `Dfn` runs away on a hard cold charge** (found 2026-12-23,
  `phase-13-slice-c-dfn.md`): its growth reads a potential its own drop is part of, so past a micrometre
  or so at the separator node it feeds itself. Since Phase 13 slice C a tick stops at the lithium the
  node holds, so the cell conserves it and stays finite (one tick used to take 1e11 times that); the
  thickness it reaches there is still the growth law outside the storage data it was fitted to. A cell
  the BMS protects (`t_charge_min`) does not get there.
* ~~**A `Dfn` books the equilibrium voltage's fall across a long step as heat.**~~ —
  **closed 2026-09-23** (`dfn-end-of-step-heat.md`): the heat is read at the end of the
  step off the cell's own solve, for the report and the network both (1.03 K against
  1.06 K, was 3.71 K). The `Spm`'s trapezoid was measured for it and refused: it
  undershoots, and costs a second solve.
* **Voltage holds the model cannot reach inside its range stay unconverged.**
  `voltage-target-blowup.md` counted 11 of 810 in-window solves on a scattered 1S3P SPM
  holding a voltage on its own knee; re-measured 2026-09-23 (`spm-end-of-step.md`, σ = 0.05
  guessed, the original's not recorded) the `Spm` count is 28 of 405 at a 1 s step and 1
  of 405 at an hour, all bounded — they now stop at the edge of the particle's range.
  ~~The `Dfn` fails 269 of 405 at an hour, unbounded~~ — **closed 2026-09-30**
  (`dfn-long-step-holds.md`): 0 of 405 at an hour and at 1 s, hottest 341.8 K, and 0
  cell-steps that fail to conserve lithium across twelve four-hour held runs (124 before).
  Two retries in the cell's own Newton, a range for the cell from conservation with the
  chemistry's empty and full as edges, and a voltage or power demand's pack current held
  to it. Bracketing was declined because the residual is not a scalar monotone one.
* ~~**The pack's damped search can stop where the demand was not met, and call it
  converged**~~ — **closed 2026-09-30** (`spm-pack-window.md`). A damped trial is now
  scored on the step the next pass would take from it, computed from the trial's own probes
  (bit-identical to that pass wherever protection binds at no new bound), so the score is
  zero only at a fixed point — a met demand, or an unreachable power's maximum-power point —
  on every model and every pass, held or not. Once trials of both signs of that step are
  known, the search narrows the bracket (regula falsi, Illinois, bisection fallback) instead
  of halving: the maximum power sits on a steep knee or, on a `Dfn`, on a corner of the
  curve, where halving crawled or never settled. Over the 4860-solve isothermal sweep, no
  answer now changes between pass caps of 31, 32 and 33 (243 `Dfn` and 244 `Spm` did on the
  parent), no solve reaches the cap, and no step reports converged while missing its demand
  (120 `Spm` did). An unreachable power that lands on its maximum says so with
  `SOLVE_UNCONVERGED`, on the porous models. (The previous slice declined bracketing inside
  the `Dfn`'s own Newton, whose residual is a vector; this one brackets the pack's single
  current, whose next step is a scalar.)
* ~~**A `Dfn` driven past empty by a `Demand::Current` does not conserve lithium**~~ —
  **closed 2026-10-05** (`porous-reversal.md`, v23): past the current that takes its bulk to
  the chemistry's empty the solid carries no more, the rest goes down the `[reversal]` ramp
  into a deficit, and the curve keeps falling by the electrodes' own kinetics at empty, which
  depend on no step length (the solve's tangent did: −0.85 V at a minute against −0.50 at ten
  seconds). The 1S3P under a 2 Ω short that reached 1e74 A on its fourth hour is bounded and
  converged; the 1S3P driven through empty at 20 A that reached inf is converged at 350–360 K;
  a rested over-drained cell reads its floor; the ledger closes linearly in `dt`. Bulk edge
  only — the `Dfn` has no closed-form surface edge — and not the next bullet, which is a
  different defect the first spike had mistaken for this one.
* **The `Dfn` has no physics past its rate limit — now diagnosed, and flagged.**
  Re-measured 2026-10-06 (`dfn-electrolyte-limit.md`), which corrects what follows: the
  failure is always at or after the cell's own 2.5 V cut-off (2–5 C from full, half and a
  fifth), so a protected pack, capped at 1.5 C, never reaches it. It is not the
  electrolyte's charge equation going singular — the conductivity floor is inert from 1e-12
  to 1e-6 — but a pinched positive electrode: full particles beside the separator, where
  there is still electrolyte, and room only deeper in, where there is none. The logarithm
  plan below is struck. A solve keeping every particle surface in range was built and
  refused: past the limit it finds no answer either, and the current's lithium leaves the
  cell's books (0.04–0.17 A·h in a minute) where the engine keeps it, at concentrations up
  to twice full. What shipped is `SURFACE_OUT_OF_RANGE`, raised when a step's answer has a
  surface past full or below empty and changing no value; it first fires on the 3 C
  scenario's 464 s cut-off step, which converged 0.22 % past full. Measured
  2026-10-05 (`porous-reversal.md`), identical on the engine before it: from 3 C up the
  electrolyte next to the positive current collector runs out mid-discharge and the Newton
  stops converging there — with 61.6 % still in the cell from full at 3 C (461 s, the 3 C
  golden's own 464 s cut-off), 34.3 % from half, 12.6 % from 20 %, and earlier at 4 and 5 C.
  At 1 C the solve never fails; at 2 C it fails only in the last 1–1.5 %, with the
  electrolyte intact and a particle surface nearly empty. Past the limit a constant current
  has nowhere to go in this model, the positive particle then overfills (1.47 of `c_max` at
  4 C), and the voltage runs off (−21 691 V at 455 s from half). A real cell's voltage
  collapses there and some other reaction carries a forced current; what that reaction is,
  and its parameters, nothing in this repo states — the `[reversal]` section describes the
  anode running out, a different reaction at the other electrode. The first `Dfn` spike
  read these failures as "a front node empty with up to 42 % of the bulk left"; that was its
  metric (an outer shell at 0 or 1) counting the overfilled positive particle, not the cause.
  **Spiked 2026-10-05 and recorded rather than built** (`porous-reversal.md`): a side
  reaction at the positive electrode is the energy-consistent channel, but it cannot switch
  on — the electrolyte's potential equation goes singular as its conductivity vanishes and
  the solve fails first. ~~The next step is solving the near-empty electrolyte (e.g. in its
  logarithm)~~ — struck 2026-10-06: aimed at an equation that was not failing. A channel for
  the current past the limit still needs a reaction, its parameters, and a reference that
  runs past the cut-off, and none of the three is in the repo.
* ~~**The pack's split under a current demand can cycle to its cap**~~ — **closed
  2026-10-05** (`porous-reversal.md`): with the pack current fixed every damped trial
  splits it the same way, so a split that cycles between passes — parallel cells either
  side of an edge, where one curve bends sharply — went to its cap and, on a scattered
  1S3P driven through empty at 3 C, to billions of amps. Where the loop gives up, each
  group's node voltage is now found by a bracketed search on the cells' own curves,
  committed only if every group settles. Not under an external short, and not on `Dfn`
  packs.
* ~~**A failed `Dfn` split commits NaN, and the pack never recovers**~~ — **closed 2026-10-18**
  (`dfn-split-nan.md`). Found by the Phase 12 spike's control runs; in the tree a 1S2P `Dfn` pack, one
  cell at 0.9 capacity, 1C per cell, one-hour steps, on the fine grid at 0 °C (the spike's "or 25 °C"
  did not reproduce), and in the slice's 100-run sweep of parallel `Dfn` packs on **32 runs**, nearly
  all discharges past empty. Under a current demand the pass loop swung to 1.2e10 A circulating, where
  the `Dfn`'s past-the-edge slope rounded to 0 Ω with no floor, and the next pass divided by it. Now
  every `Dfn` slope is floored, and the split itself is damped (next bullet); pinned by
  `dfn_parallel_long_step.rs`. Over the sweep: 0 runs non-finite (32), 979 unconverged steps (1406).
* **A parallel `Dfn` pack's split under a current or rest demand: damped now, and still unsettled
  past its edges** — found and partly closed 2026-10-18 (`dfn-split-nan.md`). With the pack current
  fixed every damped trial split it the same way, so the damping search could not help and the pass
  loop cycled. Now each trial walks every cell's current back towards the last accepted split until
  the residual falls, and where none does the loop keeps that split and stops, flagged — on every
  parallel group of nonlinear cells, the `Spm` and the many-particle cell included, though only the
  suite measured it there. What remains:
  **11 of the sweep's 100 runs still blow up**, finitely (a cell past the pack's current plus 1C), all
  2C per cell, or 1C at 0 °C, driven past empty or full, all 11 broken on the engine before as well;
  and past full, where this model's curve is flat, some steps that converged on that flat curve now
  say unconverged. The mismatched pair above still does not settle its **first** hour at 1C per cell
  (−3.6 and −6.7 A at 25 °C, as before; nothing full yet). Phase 12's exit 5 asks for one-hour
  convergence on exactly this pack (`phase-12-plating.md`). It **missed it first, and not on the
  split** (`phase-12-slice-b-reaction.md`): the one-hour charge leaves both cells past an edge of a
  held probe's range, every hold probe was clamped to it, and the hold stalled 1.7 to 0.03 mV short.
  **Fixed 2026-10-18** (`dfn-hold-past-edge.md`): a held `Dfn` probe is clamped to its range widened
  to take zero in, the pack's own rule; exit 5 converges at one hour. What remains is the exception
  that rule leaves — a group circulating so that a cell's committed share lies outside even its widened
  range: harmless on one sweep run (a 36 µV gap that will not close), and on one already-broken run
  (both cells overcharged to 5.19 V by an unconverged charge step) it now escalates further, 1.6e14 A
  against 144 A; the guard that would stop it, clipping a committed share, breaks the shared node.
* ~~**`Demand::Current` leaving the window is unflagged** where `Power` is~~ — **closed
  2026-08-13** (`operating-point-window.md`): a current demand raises
  `OPERATING_POINT_OUT_OF_WINDOW` too, judged per group. `Rest` is still excluded by
  demand rather than by cause. Struck here on 2026-09-23, when the count above was found
  to include it.

**Approach.** The `Spm` range is the first *valid state window* declared by a cell model.
The unconverged holds and the absurd `Dfn` current want the same kind of window
(concentrations, voltages) with a flag on leaving it, which is the honest form of the
guard `voltage-target-blowup.md` declined: not a magnitude someone picked, but a bound the
model states about itself. **The `Dfn` has one now** (`dfn-long-step-holds.md`): the currents
that keep its bulk between the chemistry's empty and full over the step, declared through
`CellModel::current_window` and held at the pack for a voltage or power demand. The `Spm`'s
surface window is the next to declare the same way; the absurd current is a current demand,
which no such range may hold.

### H9. Performance is at the budget line and the instrument cannot see single digits

**Gap.** `Pack::step` at 100S10P is under the 50 µs budget on the step loop — ~36 µs features
off, 42–46 µs fully featured, since the `R0`-grid change of 2026-10-05 — but the fully featured
figure has no criterion reading yet (`ocv-segment-hint.md`). Since 2026-10-06 each cell
reuses the pack's RC decay instead of recomputing it, and the transcendentals go through
`libm` (H5): 30.1 / 35.8 µs at 5c8bc6a against 35.6 / 41.2 µs before both, best of twelve
alternating rounds on a saturated box (`cross-platform-math.md`).
The DFN and SPM benches for the cell-size change were never run. The box the measurements
were taken on has three performance states and reproducibility "is a property of the
minute" (`cell-size.md`). The DFN re-solves at a current it already probed (a priced 33 %).

**Approach.** In this order: ~~get a profiler before a fifth guessed item (the note's own
instruction)~~ — done 2026-10-05, the Windows Performance Toolkit with `samply`, symbolicated
by `llvm-symbolizer` (`ocv-segment-hint.md`); consume the DFN's converged probe (a slice, threaded through
`CellModel::advance`); write the SPM/DFN bench cases and run them only behind an
interleaved null. Do not touch the reciprocal-multiply item: it is not bit-identical and
was declined for that.

**Since 2026-09-23 the features-off figure was over the line, by more than recorded — and
since 2026-10-05 it is back under** (`ocv-segment-hint.md`). The end-of-step split's cost was
recorded as new/old 1.08, an ungated ratio on a loaded box; a long-loop instrument that
reproduces to ~1 % where criterion could not, run on every engine commit, put it at about
1.27, all of it in that one commit. About half was a second OCV-table search per cell. A
checked per-cell segment hint — bit-identical whatever it holds, so it carries no
invariant — removed both searches' cost. Criterion, registered and gated: **46.9 µs
`current`, 46.7 µs `power`, 53.3 µs `full`**, against 49.8 / 49.7 / 55.7 µs for the engine
before the split. `full` was still over; a profile (Windows Performance Toolkit installed the
same night) then put ~17 % of the step in the `R0` grid's three binary searches per cell, and
sharing its temperature bracket and hinting both axes — bit-identical — took the step loop to
0.73–0.86 of before: `full` 42–46 µs. Criterion's confirmation of that is owed (a loaded box
gave no verdict).

**Found 2026-10-08 (Phase 9 slice B): the porous models' step is not allocation-free.**
`step_allocations.rs` counted equivalent-circuit packs only; a 1S2P `Spm` allocates 4 blocks
(224 B) a step in the pass loop's scratch (`tangent`, `probed`, `i_cell`, `trial_src` /
`report_src`), and `SpmEnsemble` the same count. Moving them into pack-owned buffers is the
same lever the zero-allocation slice pulled for the linear path; the test now pins that the
many-particle cell adds none.

### H10. Smaller physics items, each one slice or less

| item | note | cost |
| --- | --- | --- |
| `[safety]` is one `Option` for two mechanisms; a lithium cell that plates but cannot run away is unrepresentable | `plating-absence.md` | schema change, snapshot bump, no file needs it yet |
| `runaway_power_w_at_onset = 0` means "reported, nothing burns" — the permissive convention plating now departs from | `plating-absence.md` | a validator rule and one doc |
| `[diffusion]`'s charge direction is unvalidated; NiMH has no Peukert fit | `diffusion-overpotential.md` | data (H3) |
| NiMH `[hysteresis]` is one width; lead-acid has no `[hysteresis]` | `phase-8-slice-c-hysteresis.md` | data (H3) — the table exists since v20 |
| Mixed ECM/SPM packs are unrepresentable though the solve is mixed-ready | `phase-6-porous-electrodes.md` | config surface + the `soc_true` question |
| BMS protection overshoot scales with `dt` because the sample rate is `dt` | `phase-2-thermal-bms.md` | accepted; document on the config |
| ~~Heat generation is held constant across a step, so a day-long step burns the day at the heat of its first instant — **measured at 6.6 K of a 20 K rise**~~ — **closed as a ledger 2026-09-23.** The thermal network integrates the exact step mean (`step-mean-heat.md`), and the *reported* pair — `q_gen_w` and `v_terminal` — is now the step's last instant on both sides, which closes the energy ledger step by step with no lag (`end-of-step-split.md`). A step-*mean* pair was the plan and was not built: the measurement for it found the parallel-group divergence instead, and once the split equalises end-of-step voltages the end is the one instant with a single node voltage. What is left is only that `q_gen_w · dt` is not the heat the pack absorbed at a coarse `dt` | `step-mean-heat.md`, `end-of-step-split.md` | a mean pair on `Telemetry` if a client ever needs it; it needs a current-weighted group mean, and at rest with circulating cells that has no voltage to divide by |
| Reading the `Spm`'s network heat at the end of the step instead of by its trapezoid is closer at an hour on three of four cases (0.81 against 0.70 K for a 0.85 K reference at C/5) and worse on a C/2 charge (5.02 against 4.11 K for 4.60 K) | `dfn-end-of-step-heat.md` | a one-line change and a sweep; mixed, so not taken |
| Snapshot body at 100S10P ≈ 600 KB is poor for a socket frame | `phase-4-server-wasm.md` | `Content-Encoding` on REST if it ever bites |
| A debug build and a release build of the engine disagree from the tenth digit on an unconverged parallel `Dfn` step (found 2026-10-18; on the engine before that slice too), and an unconverged split amplifies it to a different trajectory (±5e5 A against 27 A three steps later). `CLAUDE.md` claims determinism on the same binary only, which holds; but browser-equals-native was measured on the parity tool's cases, not on chaotic steps like these. Untraced: `powi`, exempt from the `libm` rule, is used only at exponents 2–4 and as `0.5^h`, which both builds compute by the same squarings, so probably not it | `dfn-split-nan.md` | a bisection of the first differing value; tests on such steps must not assert values that close |
| On a `Dfn` cell running the plating reaction, dead lithium grows the resistance (at `r_growth_per_capacity_loss`), which deepens the overpotential that plates more — a loop the threshold never had, and which `plating.rs`'s "cannot run away" argument (the threshold's) does not cover. One forbidden charge raises the resistance 0.25 %; nothing bounds the loop over many cold cycles (found 2026-10-18) | `phase-12-slice-c-health.md` | a fast-forward of repeated cold charges on the reaction cell, as `plating.rs::repeated_cold_charging_fades_without_running_away` does for the threshold |

---

## 3. Proposed phases

In the form the earlier phases used: a framing sentence, slices, and an exit criterion that
is a test. None of these is scheduled; each is a proposal to be spiked first, on the
Phase 6/7/8 discipline of measuring before authoring.

### Phase 9 — the phase boundary (H1)

*Framing.* Give the teaching chemistry the porous physics the other one has, without
pretending Fickian diffusion is it.

*Slices.* (A) spike: a two-particle toy with a double-well OCP, does the plateau emerge and
is the solve stable across the spinodal; (B) `CellModel::SpmEnsemble` with `N` particles
per electrode and a seeded radius distribution, validated against the existing `Spm` at
`N = 1` to the bit; (C) the non-monotone OCP for LFP's positive electrode with a cited
source and a regularisation chosen by measurement; (D) an `[spm]` section for LFP via
`tools/reference/`, a scenario, and two guided-path steps.

*Slice A ran 2026-10-06* (`phase-9-slice-a-spike.md`): slices B–D as written assume the
published OCP produces the plateau and the hysteresis, which on that measurement it does not
at an affordable particle count; the owner chose the fitted constant (under H1). **Slices B–D
are re-planned in `phase-9-lfp-ensemble.md`**, which supersedes the slice list and exit above:
an ensemble cell on the fitted constant with U0 kept at the published 3.42 V (+10.3 mV against
PyBaMM, documented), a hysteresis test at 298 K and at 263 K (where the gap is discrete,
0–27 mV by seed), and the long step's non-monotone end-of-step voltage (≤ 6.6 mV at 1 h; fine
at 15 min) recorded as a limit on steps above 15 min rather than fixed.

*Slice B built 2026-10-08* (`phase-9-slice-b-ensemble.md`): `SpmEnsemble` in the engine,
`[spm.positive.regular_solution]`, `SNAPSHOT_VERSION` 25. One particle is the `Spm` bit for
bit; on a test fixture built from the spike's parameters, 20 particles reproduce the spike's
C/20 plateau (138.44 mV over 20–80 %) and rest gaps (19.64 mV at 298 K; 23.32–27.44 mV at
263 K); 10 s sub-steps keep the end-of-step curve falling with current up to 15 min, and the
hour rises by ≤ 6.13 mV as documented. ~100–125 µs per cell per 1 s step. Next: slice C, the
chemistry file and its goldens.

*Slice C built 2026-10-08* (`phase-9-slice-c-chemistry.md`): `chemistries/lfp_26650_prada2013.toml`
(extracted, the extractor's two silent misreads fixed: a rate written `6 * 10 ** (-7)` read as
6, and the set's 298 K key in place of the functions' 298.15), the PyBaMM C/20 golden, and
`sim-data/tests/lfp_ensemble.rs` pinning criteria 2–6 on it; slice B's tests now run on the
file instead of their fixture.

*Slice D built 2026-10-08 — Phase 9 complete* (`phase-9-slice-d-lesson.md`): eight scenario
files, guided-path steps 35–37 ledgered whole, the `particles` readout row and the particle view
in the carrier diagram, `Pack::positive_particles` on the wire as the cells frame's `particles`
(`WASM_API_VERSION` 9; `sim_server::API_VERSION` stays 2, `SNAPSHOT_VERSION` stays 25).

*Exit.* A CC discharge of the LFP ensemble matches the Prada 2013 DFN reference within a
stated tolerance over the plateau; at rest after a partial charge and a partial discharge
to the same SOC the ensemble's OCVs differ by a measured, cited amount; `N = 1` is
bit-identical to `Spm`. Pinned by tests in `sim-data/tests/`.

### Phase 10 — degradation physics (H2)

*Framing.* Make at least one fade mechanism a consequence rather than a coefficient.

*Slices.* (A) `AgingModel` enum, semi-empirical law moved into it unchanged and bit-identical;
(B) reaction-limited SEI on `Spm`, consuming cyclable lithium and adding film resistance,
with PyBaMM goldens; (C) the same on `Dfn`; (D) a guided-path pair: the same cell aged by
the law and by the mechanism.

*Exit.* Calendar fade under the SEI model is `sqrt(t)`-shaped without a `sqrt` in the
code, matches the PyBaMM SEI reference within tolerance, and grows resistance without a
`r_growth_per_capacity_loss` coefficient. Pinned by `sim-data/tests/sei_golden.rs`.

*Spike ran 2026-10-09* (`phase-10-spike.md`): slice B and the exit above contradict each other
— a reaction-limited film grows linearly on a shelf (log-log slope 0.96). The owner chose the
interstitial-diffusion law (`sqrt(t)` once the film outgrows its start, and 6.5× faster stored
full than at 30 %), its rate **fitted** to the WMG LG M50 calendar data, and PyBaMM's film
resistivity kept and labelled (it makes resistance rise ~14 % per 1 % of capacity lost, ten
times today's placeholder). **The slices and exit are re-planned in `phase-10-sei.md`**, which
supersedes the list above: (A) the fit, (B) `AgingModel`, (C) the film on the `Spm`, (D) on the
`Dfn`, (E) the lesson.

*Slice C done 2026-10-15* (v26, `phase-10-sei.md` last addendum): the film grows on the `Spm`
when `AgingConfig::calendar = Film`; exits 1–4 pass in `sei_golden.rs` and `sei_film.rs`. *Exit 5
done 2026-10-15*: the WMG cells, run in the engine on their own capacity steps, score 0.6241 % RMS at 25 + 45 °C
(the fit stated 0.622) and 0.4046 % on held-out 0 °C cells (stated 0.405), inside a bar of
stated + 0.02 set before the run (`sei_wmg.rs`); the `Dfn` (D) is next. Recorded there and open: the reversal channel's
voltage on an aged filmed cell (heat booking, not a voltage step), and that the law stores 85 %
exactly like full (flat graphite potential), so the lesson cannot teach "store at 80 %".

*Slice D done 2026-10-15* (v27, `phase-10-sei.md` slice D addenda): the film grows on the `Dfn`,
one thickness per negative node, its resistance inside each node's reaction (owner's choice).
At rest it is the `Spm`'s film (to 6.5e-9, the `Dfn`'s Newton tolerance); under ±0.25-capacity
cycling against a PyBaMM DFN on the engine's grid it grows the same lithium to 1.2 % at 1C and
1.8 % at 2C and the same spread across the electrode (4.14× and 30.1× at the separator against
PyBaMM's 4.13× and 29.9×), inside bars set from a measured floor before the comparison
(`sei_dfn.rs`). The WMG cells on the `Dfn`, reported only by owner choice, score 0.6231 % and
0.4051 % (the `Spm`: 0.6241 / 0.4046).

*Slice E done 2026-10-15 — **Phase 10 complete*** (`phase-10-slice-e-lesson.md`): guided-path
steps 38–40, a ninth chapter, one LG M50 cell on a shelf for 365 days — full under the drawn
curve (15.86 points, the unfitted placeholder), full under the film (1.40), at 30 % under the
film (0.21, 6.65× less, where the drawn curve's same comparison is 1.70×). Step 8 stayed where it
was (owner's choice). The page's speed slider reaches 10⁶×, held to 20 000 steps a second; a step
without its own `dt` no longer inherits another step's; on the steps whose arms run to it (opt-in), Load and Restart re-arm the step's mark.
Recorded: the spike's "14 % resistance per 1 % capacity" is not what the engine's `soh res`
reports (about 1–3) — mostly because slice A refitted the film's resistivity 3.6× below PyBaMM's
— and `soh res` is not comparable across storage levels.

### Phase 11 — the fitting pipeline (H3)

*Spike ran 2026-10-15* (`phase-11-spike.md`): the exit below is **not reachable** by this phase —
fifteen of the LG M50 file's labelled constants (runaway, plating, over-discharge, cycle fade,
the film's initial thickness) have no source the project holds. The circuit fit cuts the error
against the DFN from 10.3 to 4.0 mV RMS at 25 °C, but Chen2020 barely gets colder at pulse currents
(54 A for 10 s at −10 °C where LG's specification sheet gives 14; ORegan2022 gives 22), entropic heat can reach only the
circuit without Rust, and the fitted circuit moves 25 lesson claims in steps 2, 12 and 14 —
two of those lessons (identical teeth; "×3 because linear") need redesigning, not re-measuring —
and falsifies one sentence of step 13. **The slices and exit are re-planned in
`phase-11-fitting.md`**, which supersedes the list below: the owner narrowed the exit to what has
a source, cited LG's sheet, and chose entropic heat and the electrolyte's cold in all three
models, one cell across them (v28).

*Framing.* Retire placeholders by measurement, one file at a time, without touching Rust.

*Slices.* (A) `fit_ecm.py` against the LG M50 DFN goldens; the ECM half of that file
becomes a fit with a residual; (B) entropic coefficients where a set publishes them;
(C) a re-fit of lead-acid's `[diffusion]` against full discharge curves rather than a
capacity table; (D) the claims re-measurement each of those forces.

*Exit.* No constant in `nmc_21700_lgm50.toml` is labelled "placeholder"; the ECM-vs-SPM
pulse lessons quote numbers from a fitted circuit; every fit's residual is in its
provenance line. Pinned by a test that greps the shipped files for the label.

*Built 2026-10-15* against the re-planned exit (`phase-11-fitting.md`); five of six criteria met
as written, exit 5 closed 2026-10-17 on a recorded miss the owner accepted (re-judged on its
original bar against a converged reference, it failed only at the knee):
the circuit fitted and its rerun identical; its replay of the DFN within the bar set before the
run; the placeholders exactly a fixed list (`lgm50_provenance.rs`, 19 — one more than the plan
named: resistance growth is bounded by the WMG cells, not fitted); entropic heat and the
potential's shift in all three models, every energy ledger closing; the cold `Dfn`
(`dfn_cold.rs`) — **whose bar set before the run failed** (415 mV on the recommended grid, the
electrolyte's diffusivity under-resolved cold), and whose final bar was set after measurement
and says so; and the suite green with steps 12 and 14 redesigned. Recorded limits: a `Dfn`
under a thermal network wants steps of at most 15 min; the recommended grid cuts off 5.3 %
early at −10 °C against a converged reference. Re-judged 2026-10-17 (the first cold reference
was not converged across the cell; nor was the 25 °C 3C one, regenerated the same day,
`dfn-fine-grid.md`): the opt-in fine grid meets the cut-off but misses the 12 mV whole-run bar
at the knee, 67 mV, a record the owner accepted as the exit. It ships as a toggle in the page. Lead-acid's refit (slice C above) was left out by the owner and stays under H3.

### Phase 12 — plating as a side reaction (H2) — *proposed 2026-10-17, chosen by the owner; spiked 2026-10-18 (`phase-12-spike.md`), the owner's decisions in; planned 2026-10-18 (`phase-12-plating.md`), after `dfn-split-nan.md`; slice A done 2026-10-18 (`phase-12-slice-a-reference.md`: k = 4.8e-11 m/s, a closed-loop PyBaMM reference); slice B built 2026-10-18 (`phase-12-slice-b-reaction.md`: the reaction in the `Dfn`, v29, 5 s sub-steps; exit 3 met by `plating-hold-pieces.md`; exit 5 finite and on target at one hour after `dfn-hold-past-edge.md`, its first hold step flagged by the cells' own solves after the overfill, accepted by the owner); slice C built 2026-10-18 (`phase-12-slice-c-health.md`: health, flag and dendrite short from the reaction, v30); slice D built 2026-10-19 (`phase-12-slice-d-lesson.md`: guided-path steps 41–44 and a `plated` readout, `WASM_API_VERSION` 11), after `plating-unconverged-runaway.md` stopped a failed solve's plating from running to NaN — **complete 2026-10-19***

**The plan replaces the slices and exit below**, which were provisional on the spike: there is no PyBaMM
reference for the law the owner chose, and plating is on the `Dfn` alone. They are kept as the proposal
was written.

*Framing.* Make cold-charge damage come out of the electrode instead of a threshold: lithium
deposits as metal wherever the negative electrode's potential against lithium falls below zero,
at a rate set by Butler–Volmer kinetics — PyBaMM's `"lithium plating"` option (O'Kane 2020,
2022). Onset becomes a smooth function of temperature, rate, state of charge and position in
the electrode, and the lost lithium leaves the negative particle, so capacity is read off the
electrodes as the Phase 10 film's is.

*How this differs from Phase 10.* The film grows on the aging sub-clock and never touches the
electrical solve. Plating is a **fast** side reaction: part of a charging cell's current goes to
it within the step, so it lives inside the per-step solve, and it can break three things the
film could not — (i) the pack's bracketed search assumes each cell's end-of-step curve falls
with current, and a current diverted into plating changes that curve; (ii) the charge and
energy ledgers, now that lithium can leave the particle as metal; (iii) convergence and
boundedness at long steps (`dt` of 15 min and 1 h) on a parallel group and under a voltage
hold, which is where every past long-step regression was found.

*Slices (to be re-planned after the spike, as Phases 9–11 were).*

- **(A) Spike, predictions registered before each run.** In order, each one able to stop the
  phase:
  1. **Is there anything to emerge?** Run the v28 `Spm` and `Dfn` on LG M50 through a cold
     fast charge (0 and −10 °C, 1C and 2C) and read the negative electrode's surface potential
     against lithium. If it never goes below zero, Chen2020's cold kinetics and diffusion are
     not slowing enough (Phase 11: Chen2020 "barely gets colder"), and the real slice is the
     negative electrode's temperature dependence, not plating. Compare the onset against a
     PyBaMM run with plating on, at `rtol` 1e-10 and an explicit `x_pts` (the default x-grid is
     not converged in the cold, `dfn-fine-grid.md`).
  2. **Is there a source?** `phase-11-spike.md` found none in hand for the plating constants;
     `OKane2022`'s plating block (rate constant 1e-9 m/s, transfer coefficient 0.65, dead-lithium
     decay 1e-6 /s) sits in a set that "does not claim to be representative". Search for
     LG M50 (or any graphite) cold-charge data. **Stop and ask** before planning: with no source,
     the exit can promise only "the mechanism, labelled placeholders, matching PyBaMM".
  3. **Does the solve survive it?** A toy side-reaction branch on the `Spm`: does the end-of-step
     curve still fall with current, do the charge and energy ledgers close, and does a 1S2P
     cold charge and a voltage hold converge at 15 min and 1 h.
  4. **LTO sanity:** a negative electrode ~1.55 V above lithium plates nothing from the
     physics, with no gate.
- **(B) Plating on the first porous model** — which one is owner decision 2. Plated lithium
  per cell (`Spm`) or per negative node (`Dfn`); one snapshot bump (28 → 29) with its pair test.
- **(C) The other porous model**, if the owner wants both.
- **(D) The lesson:** the same cold fast charge on the threshold cell and on the side-reaction
  cell, in the ninth chapter or a new one.

*Owner decisions the spike will bring back, in plain terms.*

1. **Can plated lithium come back?** PyBaMM offers irreversible, reversible and partially
   reversible (some re-dissolves on the next discharge, the rest becomes "dead" lithium). The
   partial option gives a short voltage plateau at the start of the next discharge — the
   signature labs use to detect plating, and the most teachable one.
2. **Which models.** The `Spm` has no electrolyte, so its whole negative electrode plates at once
   and onset comes late; the `Dfn` plates first at the separator, as real cells do. `Dfn` first,
   or both with the `Spm`'s limit recorded.
3. **What happens to the threshold.** The equivalent circuit keeps `t_plating_min_k` /
   `plating_c_threshold` either way (it has no electrode potential). On a porous cell running
   the side reaction, `PLATING_RISK` would mean "plating current above zero", and
   `plating_fade_per_ah` would be replaced by lithium actually leaving the particle — opt-in,
   as `AgingConfig::calendar = Film` was.
4. **The dendrite short.** Keep the seeded random roll, with its hazard tied to the lithium
   actually plated rather than to amp-hours charged past a threshold.

*Exit (provisional — the spike's answers to A1 and A2 decide what it may say).* On the chosen
porous model, a cold fast charge plates with no threshold in the code; onset and plated lithium
match a PyBaMM plating reference on the engine's grid within bars set before the run; capacity
loss is read off the electrodes; every energy ledger closes; a parallel group and a voltage
hold converge at 15 min and 1 h steps; LTO plates nothing. Pinned by a
`sim-data/tests/plating_golden.rs`.

### Phase 13 — the porous models past full (H8) — *chosen by the owner 2026-10-20; spiked 2026-10-20 (`phase-13-spike.md`); the owner's decisions in the same day: gross overcharge only, named reactions (plating, and electrolyte oxidation at the positive), the cold hold as a last slice, `Spm` then the many-particle cell then the `Dfn`; planned 2026-10-20 (`phase-13-past-full.md`), its owner questions answered: deposition only at the edge on cells without the reaction, placeholder constants, a lesson slice E*

*Framing.* A porous cell charged on past full must stop where its particles do, and send what they
cannot take somewhere physical, so that the lithium book, the energy ledger and the road to
runaway all close on physics rather than on impossible concentrations.

*What the spike counted* (one cell, BMS off, a constant current pushed one capacity in from 80 %):
on the `Spm`, the `Dfn` and the many-particle cell every amp-hour past full goes into the particles —
a negative at 1.44–1.83 of `c_max`, a positive bulk at −0.21 to −0.78. The space between the cell's
full and its particles' limits is real (on LG M50 the negative reaches `c_max` 0.4–0.8 A·h past full,
the positive empties 1.5–2.3 A·h past it); on LFP the positive is empty at full. The `Dfn`'s plating
reaction carries 85 % of the charge past full on the negative, and the positive empties regardless.
The circuit cell ignites at 1C; the `Spm` never does; the `Dfn` does at 3C, by resistive heat on an
overfilled state. PyBaMM 26.6 has no overcharge reaction to compare against.

*Slices (provisional, by the owner's answers).* A: the `Spm` — the particles stop at `c_max` and at
0, the rest goes to the chosen outlet, heat at its potential, `soc_true` and `SOC_CLAMPED_HIGH`
made truthful. B: the many-particle cell (its positive is the limit at full). C: the `Dfn`, with
the plating reaction's 1 % creep. D, if the owner includes it: the cold 4.2 V hold's kink
(`dfn-cold-hold.md`), with its own bars.

*Owner decisions* (`phase-13-spike.md` §"The owner's decisions"): named reactions — plating at a full
negative where the cell runs it, electrolyte oxidation at an empty positive — every constant a
labelled placeholder; the cold hold as slice D; the `Spm` first; an exit that promises conservation,
convergence and boundedness, not a reference curve. The plan (`phase-13-past-full.md`) mirrors
`porous-reversal.md`'s edge at the top: the particle carries no more, the rest goes to lithium
deposition or to electrolyte oxidation (exactly zero below its onset, so no golden moves).

*Progress.* Slice A (the `Spm`, v31) built 2026-10-20, scored 2026-11-15 in the plan's addendum:
seven of eight predictions met, the first after the owner kept the early past-full warning; the
eighth, cost, missed (+7–10 % on an `Spm` step inside the window), trimmed to +2 % on 2026-12-23.
Slice B (the many-particle cell, v32) built and scored 2026-12-23 (`phase-13-slice-b-ensemble.md`):
nine of eleven met; an exposed LFP cell sheds a 1C or 3C overcharge's heat and ignites at 5C. Slice C
(the `Dfn`, v33) built and scored the same day (`phase-13-slice-c-dfn.md`): ten of eleven met, runaway
at 1C and 3C, and the cold hold converges with it, which closed slice D (owner, the same day); missed, a 3 % cost on a charging step. After
a 3C overcharge some of the metal outlasts the next discharge. Slice E, the lesson, not started.

*Exit (provisional).* On each porous model, a BMS-off constant-current overcharge keeps every
particle concentration inside `[0, c_max]`, refuses what they cannot take, closes the lithium and
energy ledgers, and reaches runaway by that refused energy under a thermal network; parallel groups
and voltage holds converge at 15 min and 1 h steps past full; every golden unchanged.

### Not phases: ~~H5 (determinism across platforms)~~ and ~~H6 (the thermal integrator)~~

Each is one slice with a perturbation table and belongs before Phase 9 rather than after
it, because both change what every later golden is allowed to promise. **H6 is done**
(2026-09-08) and in the event it changed no golden at all, because the new integrator is
gated above every `dt` any golden uses. **H5 is done** too (2026-10-06), and its
predicted re-pinning cost did not exist: no test moved.

---

## 4. Structure and process items

* **`CLAUDE.md` drifted from the code three times before this file existed** (the
  `ChemistryRegistry` that never was, the RC growth the spec had and the code did not, the
  OCV temperature correction the spec had and the code did not). The API sketch is now
  corrected; the rule going forward is that a spec-versus-code disagreement is a finding
  to be written up, and the code is presumed right until the note says otherwise.
* **No CI configuration exists**, by decision (`phase-4-server-wasm.md`): the gates are the
  two commands in the README. The first hosting-specific file in the repo should be a
  workflow that runs exactly those, plus a `wasm-pack build` check, and nothing that needs
  a Godot binary.
* **`crates/sim-data/tests/path_claims.rs` is 18 000 lines** and is the single largest file
  in the workspace. It works, its rules are documented at length inside it, and splitting
  it is worth doing only when a rule changes; it is named here so nobody is surprised.
* ~~**The guided path has no argument about how many steps it should have**~~ — **decided
  2026-10-08** (`path-chapters.md`): one path in its existing order, under chapter headings,
  with a menu that jumps to a chapter's first step on a freshly built pack. Steps keep one
  numbering across the path because the prose cites them by number; themed tracks were
  declined for the rewrite they cost. A new lesson goes into a chapter (Phase 10's aging
  lessons went into a new ninth one; the idle-wear step stayed in the third by owner choice,
  so nothing renumbered), and
  `sim-data/tests/path_chapters.rs` holds every chapter to opening on a step that builds its
  own pack.
* **The out-of-tree trajectory instrument** (`ANCHORS.md`, not in this repo) is stale by at
  least one slice and has four documented blind spots. H5 was what would let it come in, and
  is closed (2026-10-06): it can come in now, as a native-versus-wasm parity check rather
  than a committed baseline.
* **`docs/plans/` has an index now** (`docs/plans/README.md`). Add a row per note.
* **Possible future step: merge the integration tests into fewer test binaries** (proposed
  2026-11-22, not scheduled; the owner decides). Each file under `crates/*/tests/` is built
  as its own program — 40 in `sim-core`, 52 in `sim-data`, 5 in `sim-server`, 3 in
  `sim-godot`, 1 in `sim-wasm`, 101 in all — and every one links its own copy of the engine
  and has its own debug-symbol file and incremental cache. That is most of what a build
  writes to disk: a cold `cargo test --workspace --no-run` is 3.4 GB even after line-table
  debug info only (6.7 GB before; commit bcab609), and `target/` had reached 33.5 GB from
  the old copies Cargo keeps (`tools/trim-target.ps1` now clears it above 12 GB).
  *The change:* per crate, one `tests/<name>/main.rs` (or a handful, split by speed — e.g.
  the hour-long porous runs apart from the fast ones) that declares the existing files as
  modules, so the test code itself does not move. *Gains:* build size and link time fall
  roughly with the binary count (not measured yet — measure a cold `--no-run` before and
  after, as bcab609 did); one link per crate instead of dozens per edit. *Costs:* test names
  gain a module prefix and `cargo test --test <file>` filters stop working, which the
  suite-timing work and many plan notes' recorded commands rely on; tests in one binary share
  a process, so any test that relies on process-wide state (environment variables, the
  working directory, a fixed port in `sim-server`) must be checked first; and a crash that
  ends the whole process (a stack overflow, an abort) takes down every test in the merged
  binary rather than one file's worth — an ordinary panic still fails only its own test. Do it crate by crate, `sim-core` first, and
  update the recorded commands in the same commit.

---

## 5. Closed since the notes were written

Recorded so the inventory above is not re-derived from stale "Still open" sections:

| item | opened in | closed by |
| --- | --- | --- |
| protection chatters at the top of charge | `energy-hole.md` | `protection-chatter.md` (v12) |
| balancing has the same bandless comparator | `protection-chatter.md` | `balancing-chatter.md` (v13) |
| the low clamp fabricates energy | `energy-hole.md` | `low-clamp-reversal.md` (reversal branch) |
| over-discharge is free | `low-clamp-reversal.md` | `reversal-damage.md` |
| lead-acid rate behaviour is wrong (25.7 points) | `lead-acid-data-only.md` | `diffusion-overpotential.md` (3.3 points) |
| sodium-ion loop width understated below 35 % | `sodium-ion-chemistry.md` | `hysteresis-width-over-soc.md` (v20) |
| DFN aging-vs-resistance-growth unverified | `phase-7-dfn.md` | `dfn-aging-gap.md` |
| LTO plating sentinel / "a gate nobody prices" | `phase-8-slice-a-lto.md` | `plating-absence.md` (v19) |
| surface-vs-bulk stoichiometry not on the wire | `spm-scenario.md` | `surface-vs-bulk.md` |
| no DFN scenario file | `dfn-aging-gap.md` | `dfn-scenario.md` |
| the NiMH peak is a one-timestep corner | `phase-8-slice-c-spike.md` | `charge-acceptance.md` (v21) |
| the step-19 wedge | `surface-vs-bulk.md` | `path-wedge.md` (a renderer crash, not a lesson) |
| no per-cell current accessor | `phase-6-porous-electrodes.md` | `per-cell-current.md` (`CellView::current_a`, no snapshot bump) |
| thermal integration invalid above a 1.7-hour step (H6) | `phase-2-thermal-bms.md` | `thermal-implicit-integrator.md` (backward Euler above the gate, no snapshot bump) |
| the browser's wasm build and the native build part in the last bit on 33 of 54 runs (H5) | `phase-6-porous-electrodes.md` | `cross-platform-math.md` (every transcendental through `libm`; 108/108 by `tools/wasm-parity/`; no snapshot bump, no test moved) |
| ECM parallel groups and voltage holds diverge past a few hundred seconds of `dt` (11 000 K at an hour) | `end-of-step-split.md` (found measuring H10) | `end-of-step-split.md` (end-of-step sources, no snapshot bump) |
| `Spm` parallel groups and voltage holds diverge at long steps (10 000 K by the fourth hour) | `end-of-step-split.md` | `spm-end-of-step.md` (end-of-step curve, curve-read heat, no snapshot bump; past-empty physics open under H8) |
| a `Dfn` books the equilibrium voltage's fall across a long step as heat (3.7 K against 1.06 K at C/5, 55 K against 18 K at 1C) | `spm-end-of-step.md` | `dfn-end-of-step-heat.md` (end-of-step heat off the cell's own solve, no snapshot bump) |
| `Dfn` hour-long voltage and power holds unconverged and unbounded (269 of 405; 1e179 K; 3e146 A by the second hour) | `dfn-end-of-step-heat.md` | `dfn-long-step-holds.md` (Newton retries, a cell range, held pack current; no snapshot bump) |
| the pack search converging where the demand was not met, and landing an unmet power wherever the pass cap fell (120 silent `Spm` misses; 487 cap-dependent solves over the sweep) | `dfn-long-step-holds.md` | `spm-pack-window.md` (an `Spm` pack range, a trial scored on the next pass's step, a sign bracket; no snapshot bump) |
| an `Spm` driven past empty holds impossible lithium on a flat curve, fabricates energy, and blows up in parallel (NaN at 20 A on a scattered 1S3P) | `spm-end-of-step.md` | `porous-reversal.md` (surface-or-bulk reversal with a deficit, per-channel heat, a settle fallback for the split; v22) |
| over-discharge damage is ECM-only | `reversal-damage.md` | `porous-reversal.md` (the `Spm` at v22, the `Dfn` at v23) |
| a `Dfn` driven past empty runs to 1e74 A under a short, inf at 20 A, −1.6 of a stoichiometry at 1 C | `dfn-long-step-holds.md` | `porous-reversal.md` (bulk-edge reversal, kinetics-at-empty continuation; v23; the electrolyte limit stays open under H8) |
| the BMS can only coulomb-count (H7, engine half) | `ROADMAP.md` | `model-based-estimator.md` (`EstimatorConfig::Ekf`, four scenario twins; v24) |
| the LG M50 circuit is a placeholder beside extracted porous models (H3, that file) | `phase-6-porous-electrodes.md` | `phase-11-fitting.md` (fitted to the DFN by `fit_ecm.py`, slice A) |
| reversible heat is off on every lithium file, and read at one instant of a long step (H3) | `ROADMAP.md` | `phase-11-fitting.md` (ORegan2022's tables on LG M50 in all three models, v28; the exact step mean, slice C) |
