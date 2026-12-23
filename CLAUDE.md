# CLAUDE.md — batsim

Battery pack simulator in Rust. Two purposes, one engine:

1. **Pedagogy** — let users experiment with chemistries, charge/discharge regimes,
   aging, faults, and battery protection, and *see* what happens.
2. **Headless engine** — other software (eventually a Godot game via gdext) can
   step the simulation and query voltage, current, SOC, SOH, temperature, etc.

The engine is the product. Every UI, server, and game is just a client of `sim-core`.

---

## Non-negotiable design principles

1. **`sim-core` is pure.** No file I/O, no network, no threads, no wall-clock reads,
   no global state, no async. It is a deterministic state machine:
   `step(dt, demand, env) -> Telemetry`. All I/O lives in adapter crates.
2. **The pack is the first-class citizen.** A single cell is the degenerate `1S1P`
   pack. There is one public API, not a cell API and a pack API.
3. **Simulation time is decoupled from wall time.** The engine always advances by an
   explicit `dt`. Clients (GUI, Godot, server) use an accumulator to feed it
   wall-clock time. The frame rate must never define the timestep.
4. **Determinism.** Same config + same seed + same demand sequence ⇒ bit-identical
   trajectory on the same binary. All randomness comes from one seeded RNG whose
   state is part of the snapshot.
5. **Everything is snapshotable.** The entire engine state is one
   `#[derive(Serialize, Deserialize)]` value with a schema `version` field.
   Snapshot → restore → continue must reproduce the original trajectory exactly.
6. **Enum dispatch, not trait objects,** for model slots (`CellModel`, aging, etc.).
   Small known set of implementations; enums keep the state serde-friendly.
7. **Components are swappable and toggleable.** Aging, protection/BMS, thermal
   coupling, and faults are `Option`s / config-selected variants. "BMS off" is a
   supported, interesting mode, not an error.
8. **Ground truth ≠ BMS view.** The engine knows every cell's true state. The BMS
   module only consumes simulated *sensor* readings (one voltage per parallel
   group, a few temperature probes, a noisy current sensor) and maintains its own
   SOC *estimate*. The gap between truth and estimate is a feature to expose, not
   a bug to hide.
9. **Keep the door open.** Cell models live behind the `CellModel` enum with
   per-cell opaque state: the equivalent-circuit model (ECM), the porous-electrode
   `Spm` and `Dfn`, and `SpmEnsemble` — the `Spm` with its positive electrode split into
   particles that share one potential — sit there today, and another must be addable
   without touching the pack layer.
10. **Chemistry is data, not code.** A chemistry is a TOML parameter set. Adding a
    chemistry must never require a code change.

---

## Workspace layout

```
batsim/
├── Cargo.toml                  # workspace
├── CLAUDE.md                   # this file: the design contract
├── crates/
│   ├── sim-core/               # pure engine: types, models, solver, snapshots
│   ├── sim-data/               # TOML loading/validation -> sim_core::ChemistryParams, scenarios
│   ├── sim-server/             # axum: REST (setup/snapshots) + WebSocket (stream/commands)
│   ├── sim-wasm/               # wasm-bindgen build of the engine for the browser pedagogy client
│   └── sim-godot/              # gdext GDExtension: BatteryPack node, signals (Phase 5)
├── chemistries/                # *.toml parameter sets — eight ship; see "Chemistry parameter files"
├── scenarios/                  # *.toml scenarios: a pack, a chemistry, its faults; what a client loads
├── web/                        # the browser demo: one HTML file, one JS file, the guided-path claims
├── godot/                      # the Godot demo project and the Phase 5 exit gate
├── examples/                   # experiment.mjs — drive the server from outside
├── docs/
│   ├── ROADMAP.md              # every scientific hurdle the plan docs record as open, and Phases 9+
│   └── plans/                  # one design-and-measurement note per slice; README.md there is the index
├── tools/reference/            # Python + PyBaMM scripts that GENERATE golden CSVs (not shipped)
└── tests/golden/               # committed reference CSVs + tolerance tests
```

`sim-py` (PyO3 bindings, dev/validation only) is still optional and still unbuilt.

Dependency rule: adapter crates depend on `sim-core` (and `sim-data`); `sim-core`
depends on nothing in this workspace and on no runtime (no tokio, no godot, no pyo3).

---

## Units and conventions

- SI throughout `sim-core`: seconds, amperes, volts, ohms, farads, joules, kelvin.
  Convert to °C / minutes / percent only at adapter boundaries.
- **Sign convention: positive current = discharge** (current flowing out of the
  pack terminals). Charging is negative current. State this in doc comments on
  every current-carrying field.
- SOC ∈ [0, 1], SOH fields ∈ (0, 1] (capacity) and ≥ 1 (resistance growth factor).
- Every public numeric field gets a doc comment with its unit, e.g.
  `/// Terminal voltage \[V\]`.
- Plain `f64` everywhere. Do not introduce the `uom` crate; enforce units by
  naming (`heat_capacity_j_per_k`) and doc comments.

---

## Core API sketch (`sim-core`)

This is the intended shape; refine signatures as needed but keep the semantics.

```rust
/// What the outside world asks of the pack this step.
pub enum Demand {
    /// Positive = discharge [A]
    Current(f64),
    /// Positive = discharge [W]; solved with 1-D Newton on top of the current solve
    Power(f64),
    /// Hold terminal voltage (e.g. CV charge phase) [V]
    Voltage(f64),
    /// Open circuit / rest
    Rest,
}

/// Environment for this step.
pub struct Env {
    /// Ambient temperature [K]
    pub t_ambient: f64,
    /// Optional coolant temperature [K] (None = passive cooling to ambient only)
    pub t_coolant: Option<f64>,
}

pub struct Pack { /* groups: Vec<ParallelGroup>, bms: Option<Bms>, thermal: ThermalNet,
                     faults: FaultState, rng: ChaCha8Rng, sim_time_s: f64, version: u32 */ }

impl Pack {
    /// Takes the chemistry by value; there is no registry type. The adapters resolve a
    /// chemistry id to a `ChemistryParams` however they can (`sim-server` maps it to a
    /// file in its chemistry directory; a scenario may inline the TOML instead).
    pub fn new(config: &PackConfig, chem: ChemistryParams) -> Result<Self, BuildError>;
    /// Advance simulation by dt seconds. Never panics; hard faults are reported in Telemetry.
    pub fn step(&mut self, dt: f64, demand: Demand, env: &Env) -> Telemetry;
    pub fn snapshot(&self) -> Snapshot;             // serde value, versioned
    pub fn restore(s: &Snapshot) -> Result<Self, RestoreError>;
    pub fn cell(&self, series_idx: usize, parallel_idx: usize) -> CellView; // ground truth
}

/// Cheap summary returned every step. Per-cell arrays available on request.
pub struct Telemetry {
    pub v_terminal: f64,           // [V]
    pub i_actual: f64,             // [A] may differ from demand if BMS derates/opens
    pub soc_true: f64,             // ground truth
    pub soc_bms: Option<f64>,      // BMS estimate (None if BMS disabled)
    pub t_min: f64, pub t_max: f64,        // [K]
    pub v_cell_min: f64, pub v_cell_max: f64,
    pub soh_capacity: f64, pub soh_resistance: f64,
    pub flags: EventFlags,         // bitflags: OV, UV, OC, OT, UT, PLATING_RISK,
                                   // BALANCING, CONTACTOR_OPEN, VENTED, THERMAL_RUNAWAY, ...
}

pub enum CellModel { Ecm1Rc(EcmState), Ecm2Rc(EcmState), Spm(Box<SpmState>), Dfn(Box<DfnState>),
                     SpmEnsemble(Box<EnsembleState>) }
```

Topology is config: `PackConfig { series: u16, parallel: u16, chemistry: ChemistryId,
scatter: Scatter { capacity_sigma, r0_sigma, seed }, bms: Option<BmsConfig>,
aging: Option<AgingConfig>, thermal: ThermalConfig, ... }`. Config structs are serde
and double as the scenario file format.

---

## Physics spec — v1

### ECM cell (Thevenin, 1–2 RC pairs)

- `V = OCV(soc, T) − I·R0(soc, T) − Σ V_rc,k` (discharge-positive I).
- OCV: monotone lookup table over SOC with linear interpolation; optional
  `dOCV/dT` table for temperature correction and entropic heating. Optional
  resting-voltage hysteresis per chemistry (`[hysteresis]`, e.g. NiMH).
- **RC pairs use the exact exponential update** for piecewise-constant current
  over the step — no numerical integration, unconditionally stable at any dt:
  `V_rc ← V_rc·exp(−dt/τ) + R·I·(1 − exp(−dt/τ))`, with `τ = R·C`.
  This is what lets the same code path serve real-time GUI stepping and
  months-long aging fast-forward.
- SOC by coulomb counting: `soc ← soc − I·dt / (3600·capacity_ah·soh_capacity)`,
  clamped to [0, 1] with a flag when clamping occurs (over/under-charge attempt).
  The **lower** bound does not truncate: charge drawn past empty is carried in a sibling
  `soc_deficit` and the cell's OCV falls through the `[reversal]` ramp to its floor, so
  the external circuit pays instead of the model inventing energy. `soc` itself still
  never leaves [0, 1], which is what keeps every table and threshold indexed on it
  unchanged. See `docs/plans/low-clamp-reversal.md`. The `Spm` has the same branch on its
  particles: past the current that takes a particle's surface or bulk to empty over the
  step, the particle carries no more and the rest goes down the same ramp into a
  `soc_deficit` of its own, repaid first by a charge and, once the surface has room, by the
  particle's own lithium. So there a deficit can coexist with `soc > 0`. The `Dfn` has the
  same branch on its **bulk** edge only (it has no closed-form surface edge), and past it its
  curve keeps falling by the electrodes' kinetics at empty, which depend on no step length.
  What neither porous model covers is the `Dfn` past its rate limit: from 3 C up, at its own
  cut-off, the positive electrode is pinched — full particles where there is electrolyte, no
  electrolyte where there is room — and the solve fails or converges on a particle surface
  past full, which `SURFACE_OUT_OF_RANGE` flags without changing a value (ROADMAP H8). See
  `docs/plans/porous-reversal.md` and `docs/plans/dfn-electrolyte-limit.md`.
- **Past full** (Phase 13, all three porous models): each particle carries no more charge
  than takes it to its own edge — the negative's surface or bulk to `c_max`, the positive's to
  empty — and the rest goes to an outlet named in `[spm.overcharge]`: lithium deposited as metal
  at the full negative (Phase 12's law, counted from the lower of 0 V and the full graphite's
  own potential, by the owner's decision), and the electrolyte oxidised at the positive, which
  also runs by potential above its onset before that edge. The metal is stored charge, counted
  in `soc_true`, stripped first by a discharge and taken back by the particle at rest; the
  oxidation's charge is reported in `i_rejected_a`, and its cation is counted as lithium
  arriving at the negative, so the lithium book closes as negative + positive + metal −
  oxidised. The oxidation runs at open circuit too: a positive resting above its onset after a
  gross overcharge discharges itself through it, slowly. `SOC_CLAMPED_HIGH` on these models still
  rises when the readout passes its window (owner, 2026-11-15) and also on any step an outlet
  carried charge. On the many-particle cell each positive particle has its own edge, re-divided every
  sub-step: a held particle's surplus goes to its neighbours, and to the electrolyte only past its
  onset or with every particle held. An exposed LFP cell sheds a 1C or 3C overcharge's heat; 5C
  ignites. On the `Dfn` the edge is per node, read off the node's potential inside the one solve; a step
  that starts at an edge solves the reaction rows for the potential (the same root, without the trap
  beside full that stalled a discharge after a cold hold), and metal strips by its own law, so after a
  3C overcharge some outlasts the next discharge (`docs/plans/phase-13-slice-c-dfn.md`). See `docs/plans/phase-13-past-full.md` and `docs/plans/phase-13-slice-b-ensemble.md`.
- **Charge acceptance** (optional, `[charge_acceptance]`): above `soc_onset` the cell stores
  a linearly falling share `η = (1 − soc)/(1 − soc_onset)` of a charging current and turns
  the rest into heat — oxygen evolution on a nickel electrode. Integrated in closed form
  (`1 − soc` decays exponentially), so the cell approaches full as an asymptote, never
  enters the upper clamp on a charge, and the refused charge takes the clamp's existing
  path (`i_rejected_a`, heat at the cell's OCV, `SOC_CLAMPED_HIGH`). ECM-only, no new
  state. What it costs the −ΔV signal, and why the onset is bounded by it, is in
  `docs/plans/charge-acceptance.md`.
- Health applies as multipliers: effective capacity = nominal × `soh_capacity`;
  effective R0 and RC resistances = nominal × `soh_resistance`. **Health only** — the
  *static* multipliers (`Scatter::r0_sigma`, `WeakCell { r0_factor }`) are named for R0
  and scale R0 alone, so an aged cell's RC pairs grow while a scattered one's do not.
  Growing an RC resistance lengthens its time constant with it; the capacitances are
  never scaled. See `docs/plans/rc-resistance-growth.md`.

### Pack electrical solve (closed form — no iterative solver in v1)

- Over one step, each cell is a Thevenin source `E_k = OCV_k − Σ V_rc,k` behind
  `R_k = R0_k` — read at the **end** of the step on an ECM pack with `dt > 0`: the RC
  pairs' exact exponential and the charge the step moves along the OCV segment are
  folded in (`E_k += Σ V_rc,0·(1 − e^(−dt/τ))`, `R_k += Σ R_rc·(1 − e^(−dt/τ)) +
  (dOCV/dsoc)·dt/(3600·Q)`). That makes the split and the demand solve backward Euler on
  the cells' coupling through their node. The start-of-step line held for a long step was
  explicit Euler, and a parallel group or a voltage hold diverged from a few hundred
  seconds of `dt` up — 11 000 K at an hour, reached by no test because every long-step test
  was a single cell under a current demand. A zero-length step still reads the
  start-of-step line. The porous models read the end of the step too: the `Dfn`'s
  `probe_at` is a backward-Euler solve, and the `Spm`'s diffuses the particles over the
  step under the current being tried before reading the surface. See
  `docs/plans/end-of-step-split.md` and `docs/plans/spm-end-of-step.md`.
- **Parallel group** carrying group current `I_g` (discharge-positive):
  node voltage `V = (Σ E_k/R_k − I_g) / (Σ 1/R_k)`, then per-cell
  `I_k = (E_k − V)/R_k`. Currents naturally split by state — a low-resistance or
  high-SOC cell takes more load. This is where imbalance physics emerges; do not
  shortcut it by averaging cells.
- **Series**: identical current through every group; terminal voltage = Σ group V.
- A current or rest demand whose split the pass loop cannot settle within its cap — parallel
  cells either side of an edge, where one curve bends sharply — is settled after it by a
  bracketed search on each group's node voltage: every cell's curve falls with its current,
  so the root exists. Commit-or-nothing, only where the loop gave up, so a converging step
  is untouched; not under an external short, and not yet on a pack with a `Dfn` cell. See
  `docs/plans/porous-reversal.md`. Inside the loop, under the same demands, the split itself is
  damped on any group of two or more nonlinear cells: a pass whose full step does not lower the
  residual walks each cell's current back towards the last accepted split, and where no such blend
  does, the step keeps that split and stops, flagged `SOLVE_UNCONVERGED` — so a failed split can no
  longer commit NaN. Measured on parallel `Dfn` packs (32 of 100 sweep runs NaN before, 0 after;
  11 still blow up, finitely, driven past empty or full at 2C or cold); on the `Spm` and the
  many-particle cell only by the suite. See `docs/plans/dfn-split-nan.md`.
- `Demand::Power(P)`: Newton-iterate on pack current with `P = V(I)·I`
  (converges in a few iterations; guard with bisection fallback and iteration cap).
- `Demand::Voltage(V)`: solve for I from the same linear Thevenin aggregate
  (closed form). Used for CV charging; combined CC-CV is a client-side policy.
- A voltage or power demand's current is chosen by the engine, so on a porous pack it is
  held to the range each cell can carry over the step: the pack current to the currents
  that keep every cell's bulk between the chemistry's empty and full — from conservation,
  no invented constant — and, on the `Spm`, its particle surfaces inside `(0, c_max)` too.
  A demand the cells cannot meet inside it stops at the edge, and a power past the most the
  cells can give lands on their maximum-power point; both converge and say so with
  `SOLVE_UNCONVERGED`. Both ranges take zero in — the pack's, and since 2026-10-18 each held `Dfn`
  probe's — so a cell already past an edge may rest or move back, never further out
  (`docs/plans/dfn-hold-past-edge.md`). A current demand is never held. The damped search scores a trial on
  the step the next pass would take from it, and narrows a sign bracket once one is known,
  so where an unmet demand lands does not depend on the pass cap. See
  `docs/plans/spm-end-of-step.md`, `docs/plans/dfn-long-step-holds.md` and
  `docs/plans/spm-pack-window.md`.
- **The many-particle cell** (`SpmEnsemble`) splits its own current among its positive
  particles each step, inside the cell — tangent passes, and a bracketed search where they
  fail to settle — so the pack sees one curve per cell as before. A long step is cut into
  sub-steps of at most `ensemble::SUBSTEP_S` (10 s, measured), a count fixed by the step
  length alone and never by the current being tried. **Its long-step limit:** the pack's
  bracketing assumes each cell's end-of-step curve falls with current; on the LFP cell it
  does at steps up to 15 min and does not at 1 h (rises of up to 6.1 mV at 15 of 20 states,
  measured on the shipped `lfp_26650_prada2013`, pinned by
  `lfp_ensemble.rs::the_hour_step_rises_where_fifteen_minutes_still_falls`). So a pack of these
  cells in parallel, or under a voltage or power demand, is not guaranteed its root at steps
  above 15 min; a single string under a current demand brackets nothing and is unaffected.
  See `docs/plans/phase-9-lfp-ensemble.md`, `docs/plans/phase-9-slice-b-ensemble.md` and
  `docs/plans/phase-9-slice-c-chemistry.md`.

### Thermal network

- One lumped node per cell: `C_th·dT/dt = Q_gen + Σ_j k_ij·(T_j − T_i)
  + h·A·(T_env − T_i)` where `T_env` is ambient or coolant.
- `Q_gen = I²·(R0 + Σ R_rc)` plus optional entropic term `I·T·dOCV/dT` — on the porous models
  a per-stoichiometry table (`[spm.*.entropic]`), and on every model the same coefficient also
  shifts the potential, `U(T) = U(t_ref) + (T − t_ref)·dU/dT`, when `t_ref_k` is stated. Its step
  mean is exact: the charge (circuit) or bulk stoichiometry (porous) moves linearly over a step
  and the tables are piecewise linear, so the reversible heat integrates in closed form
  (`docs/plans/phase-11-fitting.md`, slice C).
- **What the network integrates is the step *mean* of that, not its first instant.**
  The electrical solve runs once per step, so the RC overpotentials it froze are the
  one thing in the heat that moves within the step — and they have an exact mean,
  `R·I + τ·(V₀ − V_end)/dt`, taken from the value the RC update already produced. Held
  at the first instant instead, a day-long step burned the day at two thirds of the
  right power and landed 6.6 K low on a 20 K rise. `Telemetry::q_gen_w` reports an
  instant, not the mean: the step's **last** one, the exact partner of the end-of-step
  terminal voltage in the pack energy ledger — the one instant at which a single node
  voltage speaks for every cell of a parallel group (except on a plating pack's voltage hold cut
  into pieces, where every rate is the pieces' mean: `docs/plans/plating-hold-pieces.md`). See
  `docs/plans/step-mean-heat.md` and `docs/plans/end-of-step-split.md`. The porous models have no exact mean: the `Spm`
  integrates a trapezoid of the step's two ends, and the `Dfn` the **end** alone, chosen
  on measurement because its overpotential builds within seconds (the trapezoid read
  0.86 K for a 1.06 K rise). Both read the heat off the cell's own curve at the end of the
  step, never `U_eq,start` against the end-of-step node. See `docs/plans/dfn-end-of-step-heat.md`.
- Neighbor conductances `k_ij` from a simple grid adjacency derived from
  topology (configurable); this is what makes center cells run hot and enables
  runaway propagation. Explicit Euler is fine (thermal time constants are long);
  sub-step if `dt` exceeds a stability bound computed from `C_th` and total
  conductance. Where the sub-step that bound asks for would exceed the per-step work
  budget — above `dt ≈ 1.7 h` for the shipped parameters, which the aging fast-forward
  reaches — switch to **backward Euler** (one banded Cholesky per call, reused across
  sub-steps) rather than raising the cap: it is unconditionally stable, so there is no
  upper limit on `dt`. See `docs/plans/thermal-implicit-integrator.md`. The runaway
  reaction term stays **explicit** — it is non-linear in `T`, so an implicit step against
  it would need a Newton solve — but above the same gate the linear half of a reacting
  sub-step goes to backward Euler too, stretches with no live reaction go to the linear
  integrator, and the ignition test is re-evaluated between sub-steps instead of once per
  step. So a live `[safety]` section and a fast-forward `dt` belong in the same run. The
  reaction *does* still have a cap, and it now bounds burning alone. See
  `docs/plans/runaway-inside-a-coarse-step.md`.

### Aging (semi-empirical; runs on a coarse sub-clock, e.g. every 10 s of sim time)

- **Calendar fade**: `dQ_cal ∝ k_cal(T, soc)·d(√t)` with Arrhenius temperature
  dependence `k ∝ exp(−Ea/(R_gas·T))` and a SOC stress factor (worse at high SOC).
- **Cycle fade**: proportional to charge throughput, weighted by DOD and C-rate
  stress factors (rainflow counting is overkill for v1; throughput + stress
  weights is enough and is transparent to students).
- **Over-discharge damage**: charge delivered below empty oxidises the anode current
  collector, so it is billed per amp-hour past empty (`[reversal] fade_per_ah`) as a
  fourth mechanism beside calendar, cycle, and plating fade. Billed from the deficit, so it
  applies to every cell model. See
  `docs/plans/reversal-damage.md` and `docs/plans/porous-reversal.md`.
- **The SEI film** (Phase 10, `Spm` and `Dfn`, opt-in with `AgingConfig::calendar = Film`)
  replaces the drawn calendar curve with physics: a film on the graphite grows by PyBaMM's
  interstitial-diffusion law (`[spm.sei]`, rate fitted to the WMG LG M50 storage data), takes
  real lithium out of the negative particle and adds `ρ·(L − L0)/A_neg` in series — on the `Dfn`
  one film per negative node, its resistance inside that node's reaction, so it grows unevenly
  under load (several times faster at the separator). Its loss is
  read off the electrodes — the negative's window shortens at the top — not applied as a
  multiplier, and its resistance does not go through `r_growth_per_capacity_loss`. Cycle,
  plating and reversal stay drawn. `Pack::new` refuses it on the ECM and the many-particle cell. See
  `docs/plans/phase-10-sei.md`.
- **Lithium plating as a reaction** (Phase 12, `Dfn` only, opt-in with `AgingConfig::plating =
  Reaction`; `[dfn.plating]`): a second reaction at each negative node, sharing its `φ_s − φ_e` with
  intercalation, `J = F·k·c_e·[exp(−α·f·η) − exp((1 − α)·f·η)]` — plating only past 0 V against
  lithium, stripping back only what the node holds (capped at its reversible store over the step),
  a fixed `dead_share` lost at once. `k` is a placeholder sized on the fine grid against LG's sheet;
  there is no outside reference for the law. Its heat is booked against lithium metal at 0 V. A
  plating cell's step is marched in sub-steps of at most `dfn::PLATING_SUBSTEP_S` (5 s), a count
  fixed by `dt` alone, its tangent the whole step's (a forward sensitivity through the sub-steps):
  booked at one end-of-step potential, plating came out ×3.6 at 30 min. A **voltage hold** on such a
  pack is cut into whole pack steps of the same length (`Pack::step`): one current per long step
  could not taper, and under-booked a cold hold's plating 29 % at 15 min. Its frame reports states
  from the last piece and rates as the mean over the pieces (`docs/plans/plating-hold-pieces.md`).
  On such a cell the threshold is not evaluated (slice C, v30): `PLATING_RISK` means "lithium plated
  on this step" (never on a zero-length one); the dead lithium shortens the negative's window at the
  top as the film's does, so `soh_capacity` reads it off the electrodes, and it grows `soh_resistance`
  at `r_growth_per_capacity_loss`; reversible metal counts in `soc_true` as stored charge, so the
  reading stays flat while it strips back at rest; the dendrite short rolls per amp-hour of **dead**
  lithium at `[dfn.plating].short_hazard_per_dead_ah`, landing as `[safety].plating_short_ohms`. A
  sub-step whose solve with the reaction fails is solved without it, books no plating and stays
  flagged: booking the plating an unconverged field implied ran to NaN within a minute of rest
  after a cold 2C charge (`docs/plans/plating-unconverged-runaway.md`). See
  `docs/plans/phase-12-plating.md`, `docs/plans/phase-12-slice-b-reaction.md` and
  `docs/plans/phase-12-slice-c-health.md`.
- All mechanisms reduce `soh_capacity` **and** increase `soh_resistance`
  (roughly: each % capacity lost adds a configurable % resistance). Resistance
  growth is pedagogically important — do not model capacity fade alone.
- All aging coefficients live in the chemistry TOML with provenance comments.

### Protection / BMS (toggleable; sensor-limited)

- **Sensors** (the only inputs the BMS sees): one voltage per parallel group,
  `n` temperature probes mapped to configured cell positions, one pack current
  sensor with configurable offset/noise. Sensor faults are injected here.
- **SOC estimator**: coulomb counting on the (imperfect) current sensor, with
  drift; OCV-based correction only when the pack has rested long enough for a
  valid OCV read. On LFP the flat curve makes correction weak mid-range — this
  is intended and should be visible. Opt-in alternative (`estimator = Ekf`): an
  extended Kalman filter over an ECM built from the chemistry's **tables** and read at
  the **probe** temperature, correcting on every frame; whatever the engine models that
  the tables do not (hysteresis, aging, a weak cell) reaches it as model error, divided
  by the curve's slope. See `docs/plans/model-based-estimator.md`.
- **Protection**: over/under-voltage per group, over-current (separate charge and
  discharge limits), over/under-temperature, charge inhibit below `t_charge_min`.
  Graduated response: derate (clamp demand) → open contactor. All thresholds from
  chemistry TOML; all trips raise flags/events.
- **Balancing**: passive bleed resistor per group above a voltage threshold near
  end of charge. Enough to demonstrate why balancing exists.
- With `bms: None`, demands pass through unclamped and the emergent-failure paths
  below become reachable. That contrast is a core teaching scenario.

### Faults

- **Injectable** (timestamped queue in config or via API):
  `SoftInternalShort { cell, ohms }` (parallel leakage resistance draining the
  cell and self-heating it), `ExternalShort { ohms }`,
  `SensorStuck / SensorOffset { sensor, value }`, `WeakCell { cell, capacity_factor,
  r0_factor }` (deterministic scatter outlier).
- **Emergent** (from physics, never scripted):
  - *Lithium plating risk*: charging below `t_plating_min` at C-rate above a
    threshold sets a flag and applies accelerated fade + soft-short probability
    (drawn from the seeded RNG).
  - *Thermal runaway*: above `T_onset`, add an exothermic self-heating term
    (Arrhenius-shaped heat release with a finite per-cell energy budget); venting
    flag at `T_vent`; propagation happens through the thermal network to
    neighbors. Overcharge with BMS off must be able to reach this state.

---

## Chemistry parameter files (`chemistries/*.toml`)

One file per chemistry. `sim-data` parses and validates (monotone OCV table,
positive resistances, limits ordered, etc.) into `sim_core::ChemistryParams`.
Eight ship: LFP 26650, NMC 18650, LG M50 21700 (`[spm]`, the only `[spm.sei]`, the only
`[dfn]` and the only `[dfn.plating]`), the same LFP
26650 as a many-particle cell (`lfp_26650_prada2013`: `[spm]` with
`[spm.positive.regular_solution]`, which the plain `Spm` and the `Dfn` refuse),
LTO 20 Ah, sodium-ion 18650, NiMH sub-C (`[hysteresis]`, `[charge_acceptance]`, an OCV
temperature correction) and a 2 V AGM lead-acid cell (`[diffusion]`). Every constant carries
a provenance note, and many of those notes say "placeholder"; `docs/ROADMAP.md` lists which. The
LG M50 file's are a fixed list `crates/sim-data/tests/lgm50_provenance.rs` holds (Phase 11): it
may shrink only by a note that says what replaced each constant.

```toml
[meta]
id          = "lfp_26650_generic"
name        = "Generic LFP 26650"
provenance  = "Fitted to PyBaMM Prada2013 outputs; see tools/reference/fit_lfp.py"

[cell]
capacity_ah      = 2.5
v_max            = 3.65
v_min            = 2.0
max_charge_c     = 1.0
max_discharge_c  = 3.0
t_charge_min_k   = 273.15   # charge inhibit below 0 degC
t_max_k          = 333.15

[ocv]                        # monotone in soc; linear interpolation
soc   = [0.00, 0.02, 0.05, 0.10, 0.20, 0.40, 0.60, 0.80, 0.90, 0.98, 1.00]
volts = [2.00, 2.90, 3.15, 3.20, 3.26, 3.29, 3.31, 3.33, 3.34, 3.42, 3.60]
# optional: docv_dt_v_per_k table for entropic heating

[r0]                         # ohms, grid over soc x temp_k
soc    = [0.0, 0.5, 1.0]
temp_k = [263.15, 298.15, 318.15]
ohms   = [[0.055, 0.022, 0.018],
          [0.048, 0.020, 0.016],
          [0.050, 0.021, 0.017]]

[[rc]]                       # 1..2 pairs
r_ohms  = 0.010
c_farad = 2000.0

[reversal]                   # required: how the cell behaves BELOW empty
v_per_soc = 100.0            # OCV falls this fast per unit of over-discharge [V]
floor_v   = 0.0              # and stops here. Must be below OCV(soc = 0)
fade_per_ah = 2.2e-1         # and what it COSTS: capacity fraction lost per Ah
                             # delivered past empty (anode current-collector
                             # dissolution). Required; 0 = over-discharge is free.

[charge_acceptance]          # optional: the cell stops storing charge gradually as it fills
soc_onset = 0.985            # above this the accepted share falls linearly to 0 at full.
                             # Nickel chemistries; omit for a hard clamp at 1.0.

# Also optional, each documented on its params struct in sim-core::chem:
#   [hysteresis]  resting-voltage memory (scale_v, gamma, [hysteresis.width_over_soc])
#   [diffusion]   a Peukert-shaped rate penalty (lead-acid)
#   [spm], [dfn]  porous-electrode parameters, extracted from a PyBaMM set; with
#                 [spm.*.entropic] (entropy tables) and [dfn.electrolyte_temperature]
#                 (Landesfeind 2019's forms) since Phase 11
#   [r0] rc_t_ref_k  the RC resistances follow R0's temperature ratio from this reference,
#                 capacitance held (Phase 11; on the LG M50 file only)
#   [spm.positive.regular_solution]  u0_v, omega_ev: a two-phase (non-monotone) positive
#                 potential. Read ONLY by the many-particle cell, which reads it instead of
#                 [spm.positive.ocp]; Pack::new refuses it under Spm and Dfn
#   [spm.sei]     the SEI film's constants (Phase 10). Read ONLY by an Spm or Dfn pack whose
#                 AgingConfig::calendar is Film; every key required, unknown keys refused
#   [spm.overcharge]  REQUIRED with [spm] (Phase 13): the electrolyte's oxidation onset, exchange
#                 current and transfer coefficient, and the deposition law's rate constant and
#                 transfer coefficient — what a porous cell does with charge past its particles'
#                 edges. Read by all three porous models; every key required, unknown keys refused
#   [dfn.plating] lithium plating as a reaction (Phase 12): rate constant, transfer coefficient,
#                 dead share, dendrite hazard per dead A.h. Read ONLY by a Dfn pack whose
#                 AgingConfig::plating is Reaction;
#                 every key required, unknown keys refused
#   [diagram]     what the cell is made of, for the client's carrier diagram. Read by NO
#                 engine code (sim_data::parse_chemistry_facts); its captions are tied to
#                 [safety] and the loader rejects a mismatch. See docs/plans/carrier-diagram.md

[thermal]
heat_capacity_j_per_k = 95.0
h_area_w_per_k        = 0.35

[aging]
cal_pre_exp = 1.0e4          # provenance comment required for every value
cal_ea_j_per_mol = 5.0e4
cal_soc_stress = [1.0, 1.0, 1.4]     # at soc = 0.0 / 0.5 / 1.0
cyc_fade_per_ah = 2.0e-5
cyc_dod_stress_exp = 1.1
r_growth_per_capacity_loss = 1.5

[safety]
t_onset_k = 423.15
t_vent_k  = 453.15
runaway_energy_j = 60.0e3
t_plating_min_k = 273.15
plating_c_threshold = 0.5
```

Rule: **never invent a physical constant silently.** Every number gets a
`provenance` note (paper, PyBaMM parameter set, datasheet, or "placeholder —
order-of-magnitude only, TODO fit"). Placeholders are acceptable; unlabeled
numbers are not.

---

## Determinism rules (enforced, not aspirational)

- No `HashMap`/`HashSet` anywhere in simulation state or per-step iteration
  (nondeterministic order). Use `Vec` indexed by topology, or `BTreeMap`.
- One RNG: `rand_chacha::ChaCha8Rng` (serde feature on), seeded from config,
  serialized inside the snapshot. Never `thread_rng()`.
- No reading of wall-clock time, environment variables, or files in `sim-core`.
- No fast-math flags; plain IEEE `f64` ops. Same-binary determinism is
  guaranteed.
- **Transcendentals only through `crate::math`** (the `libm` crate), never `f64::exp`,
  `ln`, `powf` and the rest, which come from the platform's maths library and differ
  between targets. `crates/sim-core/clippy.toml` forbids them in the crate; a test that
  wants an independent `std` reference allows the lint in that file, with the reason.
  `sqrt` and `powi` are exempt (correctly rounded; multiplication).
- With that, the native Windows build and the wasm build are bit-identical — measured,
  including a snapshot handed between them, by `tools/wasm-parity/parity.mjs`
  (`docs/plans/cross-platform-math.md`). The native Godot build is the same route. Other
  targets are expected to agree and are **not** measured — do not claim them in docs.
- Regression test: run a scenario, snapshot at t/2, restore, continue; the two
  telemetry streams must be bit-identical.

---

## Testing strategy

1. **Analytic goldens** (Phase 0): constant-current discharge of a 1RC ECM has a
   closed-form solution; assert the engine matches to ~1e-9.
2. **PyBaMM goldens**: `tools/reference/` (Python, requires `pybamm`, never in the
   Rust build or CI path) generates CSVs — CC discharge at several C-rates and
   temperatures, pulse/relaxation (GITT-like), a drive-cycle profile — committed
   under `tests/golden/`. Rust integration tests compare within stated tolerances
   (ECM vs DFN reference won't match exactly; tolerances are per-scenario and
   documented in the test).
3. **Property tests** (proptest): charge conservation (∫I·dt matches ΔSOC·capacity);
   SOC stays in [0,1]; terminal voltage ≤ OCV during discharge and ≥ OCV during
   charge; parallel-group currents sum to the group current plus any shunt or bleed
   leakage (`CellView::current_a` is the branch current, not the terminal one); pack energy balance
   (electrical energy out + heat = stored energy change within tolerance);
   snapshot round-trip equality.
4. **Scenario tests**: `crates/*/tests/scenario_*.rs` (e.g. "overcharge with BMS
   off reaches runaway", "weak cell caps pack capacity", "LFP SOC estimate drifts
   mid-range") asserting on flags and key outcomes. Every client-facing file in
   `scenarios/` is loaded and run by `crates/sim-data/tests/scenario.rs`.
5. Benchmarks (criterion) for `Pack::step` at 100S10P; budget < 50 µs per step at
   that size on the dev box. **Met on the step loop; criterion owes the fully featured
   reading**: 2026-10-05, after the `R0`-grid change, 35.6–36.1 µs `current` and
   41.9–46.0 µs `full` (thermal + BMS on) on a long-loop instrument; criterion read 46.9
   and 53.3 µs before that change and had no verdict after it on a loaded box. 2026-10-06,
   after each cell stopped recomputing the pack's RC decay and the transcendentals moved to
   `libm` (5c8bc6a): 30.1 µs `current` and 35.8 µs `full`, best of twelve alternating
   rounds against 35.6 / 41.2 µs for the engine before both, on a saturated box
   (`docs/plans/cross-platform-math.md`).
   Current status, and how to measure a change on this machine:
   `docs/plans/ocv-segment-hint.md` and `docs/plans/pack-step-perf.md`.

---

## Phased build plan

Work strictly in phases; each has an exit criterion. Do not start a phase before
the previous one's tests pass.

- **Phase 0 — skeleton + single cell.** Workspace, `sim-core` types (`Demand`,
  `Env`, `Telemetry`, config structs), `sim-data` TOML loading, 1RC/2RC ECM cell,
  exact RC update, coulomb counting, CC/CV via `Demand`. *Exit:* analytic golden
  passes; LFP + NMC TOMLs load and validate.
- **Phase 1 — packs + determinism.** Series/parallel topology, closed-form group
  solve, seeded scatter, snapshots, replay + property tests, PyBaMM golden
  pipeline and first committed CSVs. *Exit:* weak-cell scenario shows pack
  capacity capped by weakest series element; snapshot replay bit-identical.
- **Phase 2 — thermal + BMS.** Thermal network, heat generation, sensor layer,
  SOC estimator, protection with derate/contactor, passive balancing.
  *Exit:* center cells run measurably hotter; LFP estimator-drift scenario passes;
  protection scenarios pass with BMS on, and the same demands violate limits with
  BMS off.
- **Phase 3 — aging + faults.** Calendar + cycle fade on sub-clock, resistance
  growth, fault queue, plating flag, runaway + propagation. *Exit:* fast-forward
  of 500 cycles shows plausible fade curve; "BMS off overcharge → runaway →
  neighbor propagation" scenario passes.
- **Phase 4 — headless server + browser demo.** `sim-server` (axum): REST for
  scenario setup and snapshots, WebSocket for telemetry stream + demand commands;
  `sim-wasm` build with a minimal HTML page plotting live curves (pedagogy MVP).
  *Exit:* an external script can run a full experiment over WebSocket.
- **Phase 5 — Godot adapter.** `sim-godot` (gdext): `BatteryPack` node, exported
  chemistry/topology properties, fixed-dt accumulator in `_physics_process`,
  signals (`protection_tripped`, `thermal_runaway_started`, `soc_changed`, …).
- **Phase 6 — porous electrodes.** Add `Spm`/`Dfn` variants to
  `CellModel`, evaluate `diffsol` for the stiff DAE solve, validate against
  PyBaMM directly. Nothing in earlier phases may assume ECM-only internals
  outside the `CellModel` enum.
- **Phase 7 — the electrolyte.** The `Dfn` half of the bullet above, split out
  once Phase 6 shipped `Spm` and declined `diffsol` on measurement. Criteria and
  slice notes in `docs/plans/phase-7-dfn.md`.
- **Phase 9 — the LFP many-particle cell.** An LFP cell whose flat plateau and rest
  hysteresis come out of its particles filling one at a time (ROADMAP H1). **Complete**
  2026-10-08: the engine (slice B), the chemistry and its golden (C), and the guided-path
  lesson (D, `docs/plans/phase-9-slice-d-lesson.md`). Plan, owner decisions and exit
  criteria in `docs/plans/phase-9-lfp-ensemble.md`; slice notes beside it.
- **Phase 10 — degradation physics.** An SEI film that ages the porous models instead of a
  drawn curve (ROADMAP H2). **Complete** 2026-10-15: the fit (A), the health split (B), the film
  on the `Spm` (C, v26) with the WMG cells run in the engine (exit 5, `sei_wmg.rs`), the film on
  the `Dfn` node by node (D, v27, `sei_dfn.rs`), and the lesson (E, guided-path steps 38–40,
  `docs/plans/phase-10-slice-e-lesson.md`). Plan and the other slice notes in
  `docs/plans/phase-10-sei.md`.
- **Phase 11 — the LG M50 file, fitted where anything can fit it.** **Complete** 2026-10-17 (exit 5
  closed on a recorded miss the owner accepted: re-judged on its original bar against a converged
  reference and an opt-in fine grid, it fails only at the knee):
  its circuit fitted to the DFN (`tools/reference/fit_ecm.py`, 4.85 mV RMS at 1C 25 °C, the
  residuals per temperature in its provenance), its limits and mass from LG's specification
  sheet (cited with its CONFIDENTIAL / Tentative marking), ORegan2022's entropy and cold data in
  all three models (v28: entropic tables and the potential's temperature shift, Landesfeind 2019
  electrolyte forms, the opt-in RC temperature rule), and the 19 constants nothing can fit on
  a fixed list `crates/sim-data/tests/lgm50_provenance.rs` holds. **Recorded limits:** a `Dfn`
  under a thermal network wants steps of at most 15 min now its transport depends on temperature
  (a half-hour 1C step books 10.5 % too much heat); at −10 °C its recommended 10/5/10 grid cuts
  off 5.3 % early against a reference converged across the cell; the opt-in fine grid
  (`dfn::FINE_*`, 40/20/40 and 40 shells, 6.2× the cost) is within 5 mV for 97 % of the run and
  misses the 12 mV whole-run bar only at the knee (67 mV, 5 s early), a record the owner accepted
  as the exit. Plan, owner decisions and slice addenda in
  `docs/plans/phase-11-fitting.md`.
- **Phase 12 — lithium plating as a reaction on the `Dfn`.** **Complete** 2026-10-19: slice A (the constant, a
  closed-loop PyBaMM reference) and B (the reaction, v29) done 2026-10-18, B's two exit misses worked
  at the owner's decision: exit 3 met (`plating-hold-pieces.md`); exit 5 finite and on target at one
  hour, its first hold step flagged by the cells' own solves after the one-hour charge overfilled
  them (`dfn-hold-past-edge.md`, accepted by the owner); C (health, flags, the dendrite short, v30)
  built 2026-10-18 (`phase-12-slice-c-health.md`): a one-minute, 4.3 mV stripping step after a cold
  charge's constant-current leg, and — older than the slice — a cold 4.2 V hold that left the `Dfn`
  unable to converge the discharge after it (`dfn-cold-hold.md`, fixed by Phase 13 slice C); D (the lesson,
  guided-path steps 41–44, a `plated` readout, `WASM_API_VERSION` 11) built 2026-10-19
  (`phase-12-slice-d-lesson.md`), its cold charges stopping just under 4.2 V with no hold, by the
  owner's decision, after a fix its measurements found first (`plating-unconverged-runaway.md`); a
  bigger current typed into them stops at 4.2 V too (the pulse program's voltage stop), and the page
  latches a notice from the first frame the model cannot answer (`SOLVE_UNCONVERGED`,
  `SURFACE_OUT_OF_RANGE`). A plain constant current typed in free play still overcharges, recorded. Plan,
  owner decisions and exit in `docs/plans/phase-12-plating.md`.
- **Phase 13 — the porous models past full** (ROADMAP H8), chosen by the owner 2026-10-20. Spiked
  the same day (`docs/plans/phase-13-spike.md`): charged on past full with the BMS off, every porous
  model stores lithium its particles cannot hold, and ignition is decided by that. Owner's decisions
  in: gross overcharge only, named reactions (plating; electrolyte oxidation at the positive), the
  cold hold as a last slice, `Spm` then the many-particle cell then the `Dfn`. Planned in
  `docs/plans/phase-13-past-full.md`; owner questions answered. Slice A (the `Spm`, v31) built
  2026-10-20 and scored 2026-11-15 in the plan's addendum: seven of its eight predictions met (the
  first after the owner kept the early past-full warning), the cost missed (+7–10 % on an `Spm` step
  inside the window, trimmed to +2 % on 2026-12-23). Slice B (the many-particle cell, v32) built and
  scored 2026-12-23 (`docs/plans/phase-13-slice-b-ensemble.md`): nine of eleven met, runaway only at
  5C on an exposed LFP cell. Slice C (the `Dfn`, v33) built and scored the same day
  (`docs/plans/phase-13-slice-c-dfn.md`): ten of eleven met, runaway at 1C and 3C, and the cold
  hold converges with it, which closed slice D (owner, 2026-12-23). Slice E, the lesson, next.
- **Phases 14 and later** are proposed, not scheduled, in `docs/ROADMAP.md`, which also
  lists every hurdle the plan documents record as open, with what each costs. Read it
  before starting anything that is not a slice against an existing phase's recipe.
- **Phase 8 — new chemistries.** One cheap-tier lithium parameter set added with
  **zero Rust changed** (the first real test of "chemistry is data, not code"),
  then the OCV hysteresis state NiMH needs — scoped together with lead-acid
  resting-voltage memory, one snapshot bump for both. A chemistry is *done* when
  a guided-path lesson teaches it. *Exit:* the four criteria in
  `docs/plans/phase-8-chemistries.md`, with two chemistries taught — **not** when
  the list of interesting chemistries runs out, because it does not.

---

## Coding conventions

- Rust stable, 2021+ edition. `cargo fmt` and `cargo clippy --workspace
  --all-targets -- -D warnings` must be clean before any commit.
- `#![forbid(unsafe_code)]` in `sim-core`.
- No panics on the public `sim-core` API path: constructors return `Result`
  (`thiserror`); `step()` reports problems via flags/events, it does not panic
  or return `Err` for physical events. Binaries may use `anyhow`.
- Doc comments on all public items; units in every numeric doc comment.
- Keep `sim-core` dependencies minimal: `serde`, `rand_chacha` (+`rand_core`),
  `bitflags`, `thiserror`, and `libm` (pinned exactly — a version bump is a numerical
  change). TOML parsing lives in `sim-data`, not core.
- Prefer small pure functions for physics steps so property tests can hit them
  directly.

## Common commands

```bash
cargo test --workspace                 # everything incl. golden + property tests
cargo test -p sim-core                 # fast inner loop
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all
python tools/reference/generate.py     # regenerate golden CSVs (needs pybamm; commit results)
node tools/wasm-parity/parity.mjs      # browser build vs native, bit for bit (build web/pkg first)
pwsh -File tools/trim-target.ps1       # cargo clean if target/ is over 12 GB (-ReportOnly to just measure)
```

**Disk:** a full test build is ~3.4 GB, but Cargo never deletes old copies, so `target/` grows
without bound (33.5 GB on 2026-11-22). At the end of a batch of work, once nothing is still using
the build, run `tools/trim-target.ps1`. Dev builds carry line-table debug info only, set in
`Cargo.toml`; keep it that way unless someone really needs a debugger.

## Never do

- Never add async, tokio, godot, or pyo3 types/deps to `sim-core`.
- Never let a client's frame rate or message rate define the physics `dt`.
- Never use `thread_rng()` or any RNG outside the snapshotted seeded one.
- Never use `HashMap` in sim state or per-step iteration order.
- Never model capacity fade without the matching resistance growth.
- Never let the BMS read ground-truth state directly — sensors only.
- Never script an "emergent" failure as an animation/state override; it must fall
  out of the physics (fault *injection* is the only sanctioned override).
- Never change snapshot layout without bumping `version` and adding a migration
  or an explicit incompatibility error.
- Never commit an unlabeled physical constant (see provenance rule).
