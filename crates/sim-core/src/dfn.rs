//! Doyle–Fuller–Newman cell model (`Dfn`) — the electrolyte stops being a constant.
//!
//! An [`crate::spm`] cell holds its electrolyte at one concentration everywhere; that
//! *is* the single-particle approximation. This model solves for it: a 1-D field across
//! the cell thickness (negative electrode → separator → positive electrode), coupled to
//! one representative particle **per x-node** rather than one per electrode, so the
//! reaction current can vary through the electrode and the electrolyte can starve.
//!
//! # Sign convention
//! Positive current = **discharge**, as everywhere else in this crate. On discharge the
//! local reaction current density `j` is positive in the negative electrode and negative
//! in the positive one — and unlike [`crate::spm`], **no per-electrode sign flip appears
//! anywhere in this file**. The molar flux leaving a particle surface is `j/F` at both
//! electrodes, because `j` already carries its own sign out of the solid charge balance.
//! `spm.rs` needs a flip only because its input is the *cell* current. Getting this wrong
//! in the spike made the discharge voltage **rise**, sat ~400 mV off the reference, and
//! still delivered amp-hours to cut-off within 1 % — so an energy-shaped check would have
//! passed it.
//!
//! # The four equations, and the one that is missing on purpose
//! Per x-node the unknowns are `(c_e, φ_e, φ_s, j)` and the rows are electrolyte mass,
//! electrolyte charge, solid charge, and Butler–Volmer. In the separator the last two
//! degenerate to the trivial `φ_s = 0`, `j = 0`, which keeps the block uniform.
//!
//! The solid-phase potential equation could have been dropped on the shipped parameter
//! set without anyone noticing — the spike measured the negative electrode equipotential
//! to within **36 µV even at 3C** (215 S/m is a lot of conductivity) against 668 mV of
//! the 899 mV gap living in `φ_e`. It is kept anyway: `σ_s` is chemistry data, a set with
//! a worse positive electrode would expose it, and a model named `Dfn` that silently
//! omits one of the DFN's four equations is the kind of quiet lie
//! [`crate::spm::MIN_SHELLS`] already refused once.
//!
//! # Why the particles are not in the Newton system
//! Each particle's backward-Euler radial solve is **linear in its own surface flux**, so
//! the surface concentration is an exact affine function of the local reaction current,
//! `c_surf = c0 + β·j`. Two [`crate::spm::diffuse`] calls per particle per **step** — not
//! per Newton iteration — give `c0` and `β`, after which the particles leave the system
//! entirely. That holds the unknown count at 4 per x-node instead of `4 + N_r`, and it is
//! why the Jacobian below is block-tridiagonal with a 4-wide block.
//!
//! # Why the Jacobian is analytic
//! Not an optimisation. The Phase 7 spike measured a dense *numerical* Jacobian with a
//! dense LU at **1154 µs** per cell-step at 10/5/10 — 849× an SPM step — and found the
//! Jacobian assembly, not the linear solve, to be the whole of it: 15 colours × 5.5 µs
//! is still 83 µs of residual evaluations per assembly. See `docs/plans/phase-7-dfn.md`.
//!
//! # Cost, measured rather than projected — and the projection was optimistic
//! `Pack::step` on a 1S1P pack at 10/5/10 with `N_r = 10`, priced in the same process as
//! the models it is compared against so the ratios hold where this box's absolutes do not:
//! **50–65× an `Spm` step at `N = 20`**, and ~350–500× an equivalent circuit's.
//!
//! The Phase 7 plan projected ~30× from a cost model of "one residual evaluation per
//! Jacobian assembly, ~3 Newton iterations". The analytic assembly did deliver that — the
//! measured figure is 13–23× *better* than the spike's dense-numerical 849× — but the
//! projection costed neither of the two things this implementation also pays per step:
//! the damping line-search evaluates the residual at least once more per iteration, and
//! the tangent's sensitivity solve re-assembles and re-factorises at the converged point
//! (see [`solve`]) rather than reusing a factorisation taken one Newton step short of the
//! answer. Both are deliberate; slice D re-measures and states the budget.
//!
//! Unlike the SPM there is no shell count to trade down — the cost is in the x-grid, which
//! is what the model is *for*. **A DFN pack of more than a few cells is not a real-time
//! configuration.**
//!
//! # Time-step envelope
//! Fixed-step backward Euler with a damped Newton, and the spike swept it: nothing fails
//! to converge up to **`dt = 60 s` at every rate to 3C**, including through complete
//! electrolyte depletion. Accuracy degrades well before convergence does (at 1C,
//! `dt = 60 s` overshoots the cut-off by ~50 s), which is the useful shape — the scheme
//! complains by being wrong slowly rather than by falling over. At `dt = 3600 s` it still
//! converges at 0.2C (10.4 mean iterations) and is **the wrong tool at 1C and above**,
//! where steps begin failing the tolerance. So `CLAUDE.md`'s "the same code path serves
//! real-time stepping and months-long aging fast-forward" holds here *with that stated
//! envelope*, unlike the SPM where it holds unconditionally.
//!
//! # What this cell shows the pack
//! Two things, and the split is the whole of the pack integration. [`source`] hands over a
//! **line** — the Thévenin tangent its own last solve produced, carried in
//! [`DfnState::tangent`] — which is a pure function of state and is where the pack's first
//! pass linearizes. [`probe_at`] then answers the iteration with the **curve**, by solving
//! the step again at the current that pass assigned.
//!
//! That costs a full nonlinear solve per pass, and it is one rather than three only because
//! the tangent comes off the same factorised Jacobian as a sensitivity solve. The pack asks
//! for the voltage and the tangent in a single call for exactly that reason: two calls at
//! one current would be two solves. A 1S1P constant-current step therefore runs two probes
//! and one [`advance`] — three solves where the cell alone needs one.

use serde::{Deserialize, Serialize};

use crate::aging::GAS_CONSTANT_J_PER_MOL_K;
use crate::chem::{
    DfnElectrode, DfnParams, ElectrodeParams, ElectrolyteRatio, OverchargeParams, PlatingParams,
    PowerTerm, ReversalParams, SeiParams, SpmParams,
};
use crate::flags::EventFlags;
use crate::math;
use crate::spm::{
    c_surface, diffuse, energy_potential, entropic_mean, film_growth_m, geometric_capacity_ah,
    mean_concentration, ocp_at, ocp_at_slope, ocp_lookup, window_fraction_neg, window_fraction_pos,
    Geometry, FARADAY_C_PER_MOL, SURFACE_EDGE,
};

/// Smallest number of finite volumes a region may be discretised into.
///
/// One, and it means something different per region. A single **separator** node is an
/// ordinary coarse discretisation of a domain with no reaction in it. A single
/// **electrode** node is a cell whose reaction distribution is uniform by construction —
/// an SPM with an electrolyte — which is a defensible cheap configuration and, unlike
/// [`crate::spm::MIN_SHELLS`]'s rejected 1-shell particle, still solves every equation
/// this model claims to solve. The interesting physics (a reaction front, a starved
/// far side) needs more, and [`DEFAULT_NODES_NEGATIVE`] and its siblings say how many.
pub const MIN_NODES: usize = 1;

/// Largest number of finite volumes a region may be discretised into.
///
/// A cost ceiling rather than a physical one: unknowns are `4 ×` the total node count and
/// the banded factorisation is linear in it, so 128 per region is already ~1536 unknowns
/// and far past the point where refining changes an answer. It exists so that a
/// mistyped config fails at [`crate::Pack::new`] instead of allocating for a minute.
pub const MAX_NODES: usize = 128;

/// Negative-electrode nodes to reach for when nothing argues otherwise.
///
/// The Phase 7 spike's convergence and cost tables were both run at **10/5/10**, which is
/// where its `dt` envelope comes from. Like [`crate::spm::DEFAULT_SHELLS`] this is a
/// recommendation, not a default anything applies silently:
/// [`crate::CellModelConfig::Dfn`] requires all three counts, because a discretisation knob
/// that fills itself in is one a caller never has to think about.
///
/// # This recommendation is cost-led, and slice D measured what it costs in accuracy
/// It was adopted from a **cost** table without an accuracy measurement. Against PyBaMM's
/// own DFN, at `N_r = `[`crate::spm::DEFAULT_SHELLS`]:
///
/// * at **1C** the x-grid is worth nothing — 5.83 mV whole-trajectory here against 6.22 mV
///   at 20/10/20, i.e. refining is very slightly *worse*, and the shell count is the knob
///   that matters (23.4 mV at `N_r = 10` against 5.8 at 20);
/// * at **3C**, where a sharp reaction front is the physics, refining is worth a great
///   deal — the cut-off lands at 464 s here against 490 s at 20/10/20 and a reference of
///   496 s, and the voltage error over the first 90 % falls from 92 mV to 21 mV.
///
/// The 3C reference is converged across the cell since 2026-10-17; against the first one,
/// on PyBaMM's default 20/20/20 (488.7 s), the same runs read 62 and 22 mV, and refining
/// past 20/10/20 looked like overshoot (`docs/plans/dfn-fine-grid.md`).
///
/// Two knobs, each decisive on a different scenario, which is why neither moved on one
/// measurement. `dfn_golden.rs`'s `refining_the_x_grid_converges_toward_the_reference` is
/// the committed form of the table above, and `sim-data/benches/dfn_pack_step.rs` prices
/// both knobs; the cost of 20/10/20 is roughly double, since the banded factorisation is
/// linear in the node count.
pub const DEFAULT_NODES_NEGATIVE: usize = 10;

/// Separator nodes to reach for when nothing argues otherwise. See
/// [`DEFAULT_NODES_NEGATIVE`]. Fewer than an electrode's because nothing reacts here —
/// the separator only has to carry a concentration gradient across 12 µm.
pub const DEFAULT_NODES_SEPARATOR: usize = 5;

/// Positive-electrode nodes to reach for when nothing argues otherwise. See
/// [`DEFAULT_NODES_NEGATIVE`].
pub const DEFAULT_NODES_POSITIVE: usize = 10;

/// Negative-electrode nodes for the **fine** grid: the opt-in alternative to
/// [`DEFAULT_NODES_NEGATIVE`] for a cell whose electrolyte profile is steep — cold, or at a
/// high rate. Like the recommendation it is applied by nothing silently; a caller asks for
/// it by writing these counts into [`crate::CellModelConfig::Dfn`].
///
/// # Why a second grid, and what it costs
/// At −10 °C the electrolyte diffuses 0.4× as fast, its profile steepens, and the
/// recommended grid cuts a 1C discharge off 5 % early. Refining converges at second order,
/// to the same place PyBaMM's own DFN converges to (cut-off at 1C, −10 °C: 2664.8, 2783.6,
/// 2806.7, 2812.2 s on 10/5/10, 20/10/20, 40/20/40, 80/40/80; PyBaMM 2787.3, 2807.5,
/// 2812.1 s on 20/20/20, 40/40/40, 80/40/80). At 1C and 25 °C it buys nothing. Fixed at
/// 40/20/40 with [`FINE_SHELLS`] before the cold test judged it
/// (`docs/plans/phase-11-fitting.md`, 2026-10-17 addenda).
///
/// Per step at 1C 25 °C, 0.1 s steps, best of six alternating rounds, against the
/// recommendation's 158 µs: 20/10/20 1.8×, 40/20/40 with 20 shells 4.1×, **this grid with
/// [`FINE_SHELLS`] 6.2×**, 80/40/80 9.3×.
///
/// # What it does not buy
/// Judged on a 12 mV whole-run bar set before each run, it **fails at the knee** both cold
/// and at 3C — 67 mV and 110 mV on the last row before the cut-off, the reference falling
/// steeply there — while its cut-off lands within 0.2 % and the run before the knee is
/// within 5 mV. The records are pinned in `dfn_cold.rs` and `dfn_golden.rs`.
pub const FINE_NODES_NEGATIVE: usize = 40;

/// Separator nodes for the fine grid. See [`FINE_NODES_NEGATIVE`].
pub const FINE_NODES_SEPARATOR: usize = 20;

/// Positive-electrode nodes for the fine grid. See [`FINE_NODES_NEGATIVE`].
pub const FINE_NODES_POSITIVE: usize = 40;

/// Radial shells per particle for the fine grid, against the recommended
/// [`crate::spm::DEFAULT_SHELLS`]. The x-grid cannot move the first step's error: it is the
/// particle's, larger cold because the solid diffuses slower — 16 mV on the first 5 s of a
/// cold 1C discharge at 20 shells, 1.7 mV at 40. See [`FINE_NODES_NEGATIVE`].
pub const FINE_SHELLS: usize = 40;

/// Floor \[mol/m³\] applied to `c_e` **inside the transport and kinetics lookups only**.
///
/// # This is a physics knob wearing a numerical guard's clothes
/// `κ_e(c_e) → 0` as `c_e → 0` degenerates the electrolyte charge equation, and the
/// reference genuinely goes there: at 3C on the shipped set PyBaMM's own `c_e` reaches
/// −0.0007 mol/m³ and 90.6 % of the run has `c_e < 100 mol/m³` somewhere. So a floor is
/// needed. What it must not be is *large*, and the spike swept it at 3C:
///
/// | floor \[mol/m³\] | t to cut-off | A·h | min `c_e` | worst iterations |
/// | ---------------- | ------------ | --- | --------- | ---------------- |
/// | 100 | 1044 s | 4.483 | −343.6 | 8 |
/// | 10 | 940 s | 4.037 | −180.0 | 16 |
/// | 1 | 885 s | 3.801 | −33.6 | 18 |
/// | 0.1 | 877 s | 3.766 | −3.58 | 19 |
/// | **0.01** | **876 s** | **3.762** | −0.29 | 21 |
/// | 0.001 | 876 s | 3.762 | −0.016 | 19 |
///
/// The answer **converges in the floor** below ~0.1, and this value sits inside that
/// plateau rather than on its edge. Read the top of the table for why it is not free to
/// pick a comfortable one: a floor of 100 buys four Newton iterations and pays **0.72
/// A·h** for them, monotonically and without raising a single flag — the run simply
/// reports a healthier cell. That is what makes this a constant that owes a test pinning
/// its **inertness** rather than its value; see `dfn_cell.rs`.
///
/// Applied to the lookups, never to the state, which is [`crate::spm`]'s `clamp_surface`
/// precedent: a cell driven somewhere unphysical keeps what it was given and has to give
/// it back.
pub const C_E_FLOOR_MOL_PER_M3: f64 = 0.01;

/// How close to full (or empty) a particle **surface** may get, as a fraction of `c_max`,
/// before the kinetics stop tracking it.
///
/// # This is the choke that ends a hard discharge, not a NaN guard
/// `i_0 ∝ √(c_s·(c_max − c_s))` is real only inside `(0, c_max)`, so *some* guard is
/// needed. But the guard's value is physics, because the vanishing of `i_0` as a surface
/// fills **is** the mechanism that ends a high-rate discharge: as `c_s → c_max` the
/// exchange current collapses, `η = (R·T/(α·F))·asinh(i/(2·i_0))` diverges, and the cell
/// hits its cut-off. Clamping wide short-circuits exactly that feedback — a clamped
/// surface no longer moves with `j` (`dcs_dj = 0`), so the reaction stops resisting and
/// the node accepts lithium without bound.
///
/// # What a wide clamp cost, measured against PyBaMM's own DFN
/// This constant was `1e-6`, inherited from [`crate::spm`]'s `clamp_surface`, and at 3C on
/// the shipped LG M50 set it drove the positive electrode's outermost shell to
/// **1.66–2.11 × `c_max`** — a solid phase holding twice the lithium it can hold. The cell
/// delivered **3.12–3.30 A·h against the reference's 2.098**, and refining the grid made it
/// *worse* (726 → 768 s against 488.7 s), because a sharper reaction front saturates its
/// most-loaded node sooner and so reaches the disabled feedback sooner. An error that grows
/// under refinement is not a discretisation error, which is what identified this.
///
/// # Why `1e-10`, which is a converged value rather than a chosen one
/// Time to the 3C cut-off at 20/10/20, against the reference's 488.7 s:
///
/// | edge | 1e-6 | 1e-7 | 1e-8 | **1e-9** | **1e-10** | **1e-12** | **1e-15** |
/// | ---- | ---- | ---- | ---- | -------- | --------- | --------- | --------- |
/// | t \[s\] | 758 | 640 | 524 | 486 | 486 | 486 | 486 |
///
/// The answer is converged from `1e-9` down and does not move for six further orders of
/// magnitude, so this constant is **inert below `1e-9` whatever its value** — the argument
/// [`C_E_FLOOR_MOL_PER_M3`] makes, in the same shape. `1e-10` is one decade inside that
/// plateau so the shipped value is not sitting on its first converged point. The
/// intermediate values are also the numerically worst (14 and 20 unconverged steps at
/// `1e-7` and `1e-8`, against 1 here): a partially-engaged clamp chatters on and off.
///
/// # [`crate::spm`]'s clamp is deliberately left at `1e-6`, and that was measured
/// An SPM has one particle per electrode and therefore only the x-averaged surface; a DFN
/// has one per x-node, and it is the *local* surface at a reaction front — spread 0.31 to
/// 1.00 across the positive electrode in the reference — that saturates. Perturbing
/// `spm.rs`'s edge to `1e-10` leaves all three shipped SPM goldens **bit-identical to 17
/// significant digits**, so it is provably unreached there. Measured rather than argued:
/// the x-averaged-quantity-stays-clear inference is exactly the one Phase 7's slice A got
/// wrong in the other direction.
pub const SURFACE_EDGE_FRACTION: f64 = 1.0e-10;

/// Floor \[S/m\] on the *effective* ionic conductivity, after the Bruggeman correction.
///
/// Distinct from [`C_E_FLOOR_MOL_PER_M3`] and not a duplicate of it: that one keeps the
/// fit's argument inside the range it was fitted on, this one keeps a face conductance
/// finite so the charge equation stays solvable. A chemistry whose conductivity fit
/// legitimately evaluates near zero inside its own range would hit this and not the
/// other.
pub const KAPPA_FLOOR_S_PER_M: f64 = 1.0e-12;

/// Convergence tolerance for the cell's Newton solve, on a **row-scaled** infinity norm.
///
/// The scaling is not decoration. The charge rows carry A/m² and the mass row
/// mol/(m²·s), and on the shipped set they differ by ~1e5 — an unscaled norm would
/// declare the mass equation converged long before it is, which is the same class of
/// mistake as a metric measuring one thing under another thing's label. Each row is
/// divided by a representative magnitude of its own terms before the norm is taken.
pub const NEWTON_TOL: f64 = 1.0e-8;

/// How many step lengths the Newton's damping line-search may try before giving up and
/// taking the smallest of them.
///
/// **Measured, not chosen.** Each attempt halves, so the smallest step considered is
/// `2^-(this-1)` of the full Newton step. Counting the steps of a 3C discharge to cut-off
/// (10/5/10, `N_r = 10`, `dt = 2 s`) that failed to meet [`NEWTON_TOL`]:
///
/// | attempts | 11 | 12 | **13** | 14 | 16 | 20 |
/// | -------- | -- | -- | ------ | -- | -- | -- |
/// | unconverged steps | 53 | 27 | **0** | 0 | 0 | 0 |
///
/// The knee is sharp and it sits at 13, i.e. the step that gets a depleted cell moving is
/// around `2^-12` of the Newton step — small enough that a search stopping one halving
/// early looks like it has hit a local minimum of the residual and gives up. The
/// trajectory those 27 steps produced was the same to every printed digit; what moved was
/// the *flag*, which is the honest thing to have moved and exactly why the flag exists.
///
/// Set past the knee rather than on it. Attempts beyond the accepted one are never made,
/// so a higher cap costs nothing on any step that converges.
const DAMPING_ATTEMPTS: u32 = 16;

/// Iteration cap for the cell's Newton solve.
///
/// Reaching it raises [`EventFlags::SOLVE_UNCONVERGED`] and the step proceeds on the last
/// iterate — `step` reports, it does not fail. Set above the spike's worst measured case
/// (21 iterations, at 3C through depletion at this floor) with room for the damping
/// line-search, so hitting it means something has genuinely gone wrong rather than that a
/// hard step needed one pass more than usual.
///
/// # What an unconverged step costs, measured
/// A converged step at the recommended grid is **360 µs** on a 1S1P pack. One that runs
/// the cap out is **8177 µs** — **23×** — because every iteration pays a Jacobian
/// assembly, a band factorisation and a damping line-search, and nothing short-circuits.
/// Measured driving `cc_discharge_3c_dfn.toml`'s configuration *past* its 464 s cut-off,
/// which is the only regime that reaches the cap on the shipped parameter set: the flag
/// first appears at 466 s, one step after the cell collapses, and then on most steps
/// after it. Nobody had priced this before `docs/plans/dfn-scenario.md`, and it is the
/// reason that scenario's guided-path mark sits 36 s past the cut-off rather than 600.
///
/// Raising the cap therefore has an asymmetric price: free on every step that converges,
/// and directly proportional on a run that has left the model's domain.
pub const NEWTON_ITER_CAP: u32 = 50;

/// Longest sub-step \[s\] a step of a cell running the plating reaction is cut into.
///
/// A backward-Euler step books its whole length at its end potential, and on a charge that is
/// the step's lowest; plating is exponential in it, so a long step over-books it — ×2.03 at
/// 15 min and ×3.60 at 30 min of the 1 s figure on a 1C charge from empty at 0 °C, while the
/// voltage and the state of charge hardly move (`docs/plans/phase-12-spike.md`, A3). So a
/// plating cell's step is marched in sub-steps of at most this, at the step's current, each a
/// full solve. The count is `dt / PLATING_SUBSTEP_S` rounded up — **a function of the step
/// length alone, never of the current being tried** (the many-particle cell's rule,
/// [`crate::ensemble::SUBSTEP_S`]), so the end-of-step curve the pack brackets is one
/// function of current and the step stays deterministic. A step of this length or less is one
/// solve, so the real-time path costs what it did. Measured, not chosen:
/// `docs/plans/phase-12-slice-b-reaction.md`.
pub const PLATING_SUBSTEP_S: f64 = 5.0;

/// Most sub-steps one plating step is cut into. Above `PLATING_SUBSTEP_S · this` (5 h) the
/// sub-step grows with the step instead, past every step length this model's envelope covers.
pub const PLATING_MAX_SUBSTEPS: usize = 3600;

/// The sub-step count for a plating cell's step of `dt` seconds: `dt / PLATING_SUBSTEP_S`
/// rounded up, at least 1, at most [`PLATING_MAX_SUBSTEPS`]. See [`PLATING_SUBSTEP_S`].
#[must_use]
pub fn plating_substeps(dt: f64) -> usize {
    if dt.is_nan() || dt <= 0.0 {
        return 1;
    }
    let m = (dt / PLATING_SUBSTEP_S).ceil();
    if m >= PLATING_MAX_SUBSTEPS as f64 {
        PLATING_MAX_SUBSTEPS
    } else if m >= 1.0 {
        m as usize
    } else {
        1
    }
}

/// Unknowns per x-node: `(c_e, φ_e, φ_s, j)`.
const NVAR: usize = 4;
/// Offset of the electrolyte concentration within a node's unknowns.
const CE: usize = 0;
/// Offset of the electrolyte potential within a node's unknowns.
const PHIE: usize = 1;
/// Offset of the solid potential within a node's unknowns.
const PHIS: usize = 2;
/// Offset of the reaction current density within a node's unknowns.
const JJ: usize = 3;

/// Half-bandwidth of the assembled Jacobian, in scalar rows.
///
/// The matrix is block-tridiagonal with `NVAR`-wide blocks, so the furthest a row reaches
/// is the far corner of a neighbouring block: `2·NVAR − 1`.
const BAND: usize = 2 * NVAR - 1;

/// Per-cell Doyle–Fuller–Newman state: an electrolyte field, one particle per electrode
/// node, a temperature, and what the last solve left behind.
///
/// Opaque to the pack layer exactly as [`crate::EcmState`] and [`crate::SpmState`] are.
///
/// # The node counts are not stored, and that is deliberate
/// They are recoverable: `c_neg.len()` and `c_pos.len()` are the electrode node counts and
/// the separator's is `c_e.len()` minus the two. Storing them as well would put the same
/// fact in two places, where a hand-edited snapshot could make them disagree. The
/// subtraction is done saturating (see [`Grid::of`]) so that a corrupt blob produces a
/// degenerate grid rather than a panic — `step` may not panic on any input.
///
/// # This snapshot is an order of magnitude larger than an SPM cell's, and that is fine
/// At 10/5/10 with `N_r = 10` a DFN cell is 25 `c_e` + 200 particle shells + 100 warm-start
/// entries ≈ **325 `f64`** against an SPM cell's ~41. No compact encoding is reached for:
/// `CLAUDE.md` asks for one serde value with a version field, and the readability of a
/// snapshot has been worth more than its size at every previous phase.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DfnState {
    /// Electrolyte concentration per x-node \[mol/m³\], negative current collector first.
    pub c_e: Vec<f64>,
    /// Solid concentration profiles, one per **negative**-electrode node, innermost shell
    /// first \[mol/m³\].
    pub c_neg: Vec<Vec<f64>>,
    /// Solid concentration profiles, one per **positive**-electrode node \[mol/m³\].
    pub c_pos: Vec<Vec<f64>>,
    /// Last converged unknown vector — the next step's Newton starting guess.
    ///
    /// **State, not a cache**, and the exact sibling of [`crate::SpmState::i_last`]. A
    /// Newton that stops at a tolerance lands somewhere that depends on where it started,
    /// so the starting point decides the trajectory at the [`NEWTON_TOL`] level. A
    /// restored cell that re-seeded from a cold default would continue a *different*
    /// trajectory, and snapshot-restore bit-identity is an exit criterion of this phase.
    pub u: Vec<f64>,
    /// Cell temperature \[K\]. Advanced by [`crate::thermal`], as every model's is — no
    /// cell model integrates its own temperature.
    pub temp_k: f64,
    /// Current \[A, discharge-positive\] this cell carried over the previous step.
    pub i_last: f64,
    /// Thévenin tangent `(E, R)` from the last solve, or `None` on a cell that has never
    /// been advanced.
    ///
    /// `R = −dV/di` comes off the converged Jacobian as a sensitivity solve — one extra
    /// back-substitution, exact to the discretisation rather than a difference quotient —
    /// and `E = V + i·R` so the line passes through the point that was actually solved.
    /// Because the solve's converged field *is* the end-of-step state, that point is also
    /// the start-of-step operating point of the step that reads this, which is what makes
    /// a stored line a tangent rather than a stale extrapolation.
    ///
    /// `None` is not "zero": it is a cell whose curve has never been evaluated, and
    /// [`source`] answers it with a documented first-order seed rather than a solve.
    pub tangent: Option<(f64, f64)>,
    /// Charge drawn past empty, as a fraction of the cell's effective capacity — the sibling
    /// of [`crate::SpmState::soc_deficit`], on the bulk edge alone: `> 0.0` only once both
    /// electrodes' bulk has reached the chemistry's empty. Past it the solid carries no more
    /// discharge, the rest of the current goes down the chemistry's `[reversal]` ramp, and
    /// a charge repays it first. See `docs/plans/porous-reversal.md`.
    #[serde(default)]
    pub soc_deficit: f64,
    /// Thickness \[m\] of the SEI film on each **negative**-electrode node's particle, in
    /// [`Self::c_neg`]'s order, or `None` on a cell whose pack does not grow one
    /// ([`crate::CalendarModel::Film`] is not selected).
    ///
    /// One per node because the reaction is not spread evenly through the electrode: under
    /// load it crowds toward the separator, so the film grows unevenly, and a thicker film at
    /// one node pushes the reaction to the others — its resistance sits inside that node's
    /// Butler–Volmer row (see [`System::kinetics`]). At rest every node grows alike.
    ///
    /// **`None` is not a zero-thickness film**, as on [`crate::SpmState::film_thickness_m`]:
    /// a fresh film is the chemistry's `[spm.sei].initial_thickness_m` at every node, and only
    /// growth past it costs lithium and adds resistance. See [`grow_film`] and
    /// `docs/plans/phase-10-sei.md` (slice D).
    #[serde(default)]
    pub film_thickness_m: Option<Vec<f64>>,
    /// Lithium plated as metal on each **negative**-electrode node's particles, or `None` on
    /// a cell whose pack does not run plating as a reaction ([`crate::PlatingModel::Reaction`]
    /// is not selected). See [`PlatedLithium`] and `docs/plans/phase-12-plating.md`.
    ///
    /// **`None` is not an empty inventory**, as [`Self::film_thickness_m`]'s is not a fresh
    /// film: it is a cell whose solve has no plating reaction in it at all, and it is what
    /// keeps every such cell's arithmetic exactly what it was.
    #[serde(default)]
    pub plating: Option<PlatedLithium>,
    /// Lithium deposited as metal on each **negative** node once its particles were full
    /// \[mol per m² of particle interface\], on a cell that runs no plating reaction: the
    /// negative's outlet past full (`docs/plans/phase-13-slice-c-dfn.md`). Reversible stored
    /// charge, stripped by the law that deposits it. All zero on a cell never charged that
    /// far, and always zero on one that runs the reaction, whose metal is [`Self::plating`]'s.
    #[serde(default)]
    pub metal_mol_m2: Vec<f64>,
    /// Lithium \[mol\] the electrolyte's oxidation at the positive has put into the cell: the
    /// charge it carried, over Faraday's constant, on the scale the particles move on. A
    /// counter that only grows; the lithium book is particles + metal (or plated) − this.
    #[serde(default)]
    pub oxidised_mol: f64,
}

/// Lithium plated on one `Dfn` cell's negative electrode, per node, in [`DfnState::c_neg`]'s
/// order, \[mol per m² of particle interface\] — the interface the reaction current density
/// is per.
///
/// Two stores, because the law strips back only what can strip: **reversible** lithium sits
/// as metal and dissolves again where the node's potential rises above lithium's, and
/// **dead** lithium — the chemistry's `dead_share` of everything that plates, set aside at
/// once — never does. Both are state: the reversible store caps the stripping current, and
/// both are lithium the cell no longer holds in its graphite.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PlatedLithium {
    /// Reversible plated lithium per negative node \[mol/m²\]. Never negative: stripping is
    /// capped at it over each step.
    pub reversible_mol_m2: Vec<f64>,
    /// Dead plated lithium per negative node \[mol/m²\]. Only ever grows.
    pub dead_mol_m2: Vec<f64>,
}

impl DfnState {
    /// A fresh cell at `soc`: every particle uniform at the concentration that state of
    /// charge implies, the electrolyte uniform at the chemistry's nominal concentration,
    /// and a Newton guess seeded at open circuit.
    ///
    /// The electrolyte's initial value is [`SpmParams::c_e_mol_per_m3`] — the number the
    /// single-particle model holds constant *is* the DFN's initial uniform field, which is
    /// the plan's "`[dfn]` extends `[spm]`" decision cashing out rather than a field this
    /// model adds.
    pub(crate) fn new(
        spm: &SpmParams,
        nodes: (usize, usize, usize),
        shells: usize,
        soc: f64,
        temp_k: f64,
    ) -> Self {
        let (n_n, n_s, n_p) = nodes;
        let x = spm.negative.stoich_min + soc * (spm.negative.stoich_max - spm.negative.stoich_min);
        let y = spm.positive.stoich_max - soc * (spm.positive.stoich_max - spm.positive.stoich_min);
        let n = n_n + n_s + n_p;
        // Seeded at open circuit rather than at zeros, so the first step's Newton starts
        // from a physically meaningful field instead of from a state no cell is ever in.
        // `φ_e = 0` is the gauge; `φ_s` is each electrode's own OCP; `j = 0` is a cell at
        // rest, which is what a cell that has not stepped yet is.
        let mut u = vec![0.0; NVAR * n];
        for (i, chunk) in u.as_chunks_mut::<NVAR>().0.iter_mut().enumerate() {
            chunk[CE] = spm.c_e_mol_per_m3;
            if i < n_n {
                chunk[PHIS] = ocp_lookup(&spm.negative.ocp, x);
            } else if i >= n_n + n_s {
                chunk[PHIS] = ocp_lookup(&spm.positive.ocp, y);
            }
        }
        Self {
            c_e: vec![spm.c_e_mol_per_m3; n],
            c_neg: vec![vec![x * spm.negative.c_max_mol_per_m3; shells]; n_n],
            c_pos: vec![vec![y * spm.positive.c_max_mol_per_m3; shells]; n_p],
            u,
            temp_k,
            i_last: 0.0,
            tangent: None,
            soc_deficit: 0.0,
            film_thickness_m: None,
            plating: None,
            metal_mol_m2: vec![0.0; n_n],
            oxidised_mol: 0.0,
        }
    }
}

/// Which of the three domains an x-node belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Region {
    /// Negative electrode.
    Neg,
    /// Separator: no solid phase, no reaction.
    Sep,
    /// Positive electrode.
    Pos,
}

/// The cell-centred finite-volume grid across the cell thickness, and the per-node
/// constants that ride on it.
///
/// Rebuilt per call rather than stored, on [`crate::spm::Geometry`]'s precedent: it is a
/// handful of multiplies from numbers already in the chemistry, and caching it would put
/// derived state inside the snapshot.
struct Grid {
    n_n: usize,
    n_s: usize,
    n_p: usize,
    /// Node widths \[m\].
    h: Vec<f64>,
    /// Electrolyte volume fraction per node.
    eps_e: Vec<f64>,
    /// Bruggeman factor `ε_e^b` per node, i.e. the multiplier on every bulk electrolyte
    /// transport property.
    bg: Vec<f64>,
    /// Interfacial area per unit electrode volume `3·ε_s/R_p` \[1/m\]; exactly `0` in the
    /// separator, which is what makes every reaction term vanish there without a branch.
    a_s: Vec<f64>,
    /// Effective solid conductivity `σ_s·ε_s^b` \[S/m\]; `0` in the separator.
    sigma: Vec<f64>,
}

impl Grid {
    /// Build the grid a state implies. `n_s` is recovered by subtraction and **saturates**:
    /// a hand-edited snapshot whose vectors disagree gets an empty separator rather than a
    /// panicking underflow.
    fn of(spm: &SpmParams, dfn: &DfnParams, sides: &Sides<'_>, s: &DfnState) -> Self {
        let n_n = s.c_neg.len();
        let n_p = s.c_pos.len();
        let n_s = s.c_e.len().saturating_sub(n_n + n_p);
        let n = n_n + n_s + n_p;
        let mut g = Grid {
            n_n,
            n_s,
            n_p,
            h: Vec::with_capacity(n),
            eps_e: Vec::with_capacity(n),
            bg: Vec::with_capacity(n),
            a_s: Vec::with_capacity(n),
            sigma: Vec::with_capacity(n),
        };
        let regions = [
            (
                n_n,
                spm.negative.thickness_m,
                dfn.negative.porosity,
                dfn.negative.bruggeman_electrolyte,
                sides.neg.a_s,
                sides.neg.sigma_eff,
            ),
            (
                n_s,
                dfn.separator.thickness_m,
                dfn.separator.porosity,
                dfn.separator.bruggeman_electrolyte,
                0.0,
                0.0,
            ),
            (
                n_p,
                spm.positive.thickness_m,
                dfn.positive.porosity,
                dfn.positive.bruggeman_electrolyte,
                sides.pos.a_s,
                sides.pos.sigma_eff,
            ),
        ];
        for (count, length, porosity, brug, a_s, sigma) in regions {
            if count == 0 {
                continue;
            }
            let dx = length / count as f64;
            let bg = powx(porosity, brug);
            for _ in 0..count {
                g.h.push(dx);
                g.eps_e.push(porosity);
                g.bg.push(bg);
                g.a_s.push(a_s);
                g.sigma.push(sigma);
            }
        }
        g
    }

    fn n(&self) -> usize {
        self.n_n + self.n_s + self.n_p
    }

    /// Index of the first positive-electrode node.
    fn first_pos(&self) -> usize {
        self.n_n + self.n_s
    }

    fn region(&self, i: usize) -> Region {
        if i < self.n_n {
            Region::Neg
        } else if i < self.first_pos() {
            Region::Sep
        } else {
            Region::Pos
        }
    }
}

/// One electrode resolved against this cell's temperature and scale factors.
struct Side<'a> {
    p: &'a ElectrodeParams,
    /// Solid diffusivity \[m²/s\] at the cell's temperature.
    d_s: f64,
    /// Exchange-current amplitude at the cell's temperature, after the resistance-growth
    /// division (see [`Sides::new`]).
    m_ref: f64,
    /// Interfacial area per unit electrode volume `3·ε_s/R_p` \[1/m\].
    a_s: f64,
    /// Effective solid conductivity `σ_s·ε_s^b` \[S/m\].
    sigma_eff: f64,
}

/// Everything a step needs that is derived from the chemistry and the cell's scale
/// factors rather than stored.
struct Sides<'a> {
    neg: Side<'a>,
    pos: Side<'a>,
    /// Charge-to-stoichiometry scale: geometric capacity ÷ effective capacity.
    ///
    /// The same quantity, with the same meaning and the same deliberate omissions, as
    /// [`crate::spm`]'s `Working::kappa` — read that doc for why it scales the flux the
    /// particles see and **not** the interfacial area or the Butler–Volmer current
    /// density. Here that split falls out cleanly: `κ` multiplies only the molar flux in
    /// [`particle_map`], while `j` itself stays geometric everywhere it appears in the
    /// charge balances.
    kappa: f64,
    /// Lumped ohmic resistance \[ohms\] after the resistance-growth multiplier.
    r_contact: f64,
    /// Electrode plate area \[m²\].
    area_m2: f64,
    /// Cell temperature \[K\].
    temp_k: f64,
    /// The temperature \[K\] the `[spm]` tables hold at (`SpmParams::t_ref_k`): where an
    /// electrode's entropy coefficient shifts its potential from (`spm::ocp_at`).
    t_ref_k: f64,
    /// What a node past its particle's charge edge sends the rest to (`[spm.overcharge]`).
    overcharge: &'a OverchargeParams,
    /// The deposition law of [`Self::overcharge`] in the form [`plating_rate`] takes. No dead
    /// share: a threshold cell's metal costs capacity through the threshold's own keys.
    deposition: PlatingParams,
    /// The negative's charge edge, full: `(c_edge, U(c_edge), i0/√c_e)`. See [`Edge`].
    full: Edge,
    /// The positive's charge edge, empty.
    empty: Edge,
    /// The chemistry's SEI film constants, if it has any. Read only where the cell's own
    /// [`DfnState::film_thickness_m`] is `Some` too (see [`Film::of`]).
    sei: Option<&'a SeiParams>,
}

/// One electrode's **charge edge**: how far a charge may take its particles' surfaces, and
/// what Butler–Volmer reads there. The other porous models' width ([`SURFACE_EDGE`]), not
/// [`SURFACE_EDGE_FRACTION`]: at `1e-10` the room left, `c_max − c_s`, is known to no better
/// than 1e-6 of itself, over the solve's tolerance (`docs/plans/phase-13-slice-c-dfn.md`).
#[derive(Clone, Copy)]
struct Edge {
    /// Surface concentration \[mol/m³\] at the edge.
    c: f64,
    /// Open-circuit potential \[V\] there, at the cell's temperature.
    u: f64,
    /// Exchange current density there over `√c_e` \[A/m² per (mol/m³)^½\].
    i0: f64,
}

impl Edge {
    fn at(side: &Side<'_>, c: f64, temp_k: f64, t_ref_k: f64) -> Self {
        let c_max = side.p.c_max_mol_per_m3;
        Self {
            c,
            u: ocp_at(side.p, c / c_max, temp_k, t_ref_k),
            i0: side.m_ref * (c * (c_max - c)).sqrt(),
        }
    }
}

impl Side<'_> {
    /// `α·F/(R·T)` \[1/V\], the Butler–Volmer exponent's scale.
    fn bv_scale(&self, temp_k: f64) -> f64 {
        self.p.charge_transfer_alpha * FARADAY_C_PER_MOL / (GAS_CONSTANT_J_PER_MOL_K * temp_k)
    }
}

/// Every particle's affine map over a step of `dt`: `(negative, positive)`.
fn particles(s: &DfnState, sides: &Sides<'_>, dt: f64) -> (Vec<Particle>, Vec<Particle>) {
    let of = |c: &[Vec<f64>], region: Region| {
        c.iter()
            .map(|c| particle_map(c, sides, region, dt))
            .collect()
    };
    (of(&s.c_neg, Region::Neg), of(&s.c_pos, Region::Pos))
}

impl<'a> Sides<'a> {
    fn new(
        spm: &'a SpmParams,
        dfn: &'a DfnParams,
        temp_k: f64,
        eff_r0_factor: f64,
        eff_capacity_ah: f64,
    ) -> Sides<'a> {
        // `eff_r0_factor` lands in the same two places it does for an SPM cell, and for
        // the same reason: the shipped chemistry's `contact_resistance_ohm` is Chen2020's
        // own **0**, so multiplying it alone would fade capacity with exactly zero
        // resistance growth — the one thing `CLAUDE.md` forbids outright. Dividing
        // `m_ref` multiplies the linearized charge-transfer resistance by the factor
        // exactly, on both electrodes. See `crate::spm::Working::new`.
        //
        // Both halves of that are measured rather than argued, in `sim-data`'s
        // `dfn_cell.rs`: dropping the divide leaves the whole DFN suite green except
        // `aging_grows_the_dc_resistance_of_the_shipped_dfn_cell`, which reports a
        // growth ratio of exactly 1, and dropping the `r_contact` multiply below changes
        // no test in the workspace — it is inert on *this* chemistry, and kept for one
        // that reports a contact resistance. See `docs/plans/dfn-aging-gap.md`.
        let side = |p: &'a ElectrodeParams, d: &'a DfnElectrode| Side {
            p,
            d_s: p.diffusivity_m2_per_s
                * arrhenius(p.diffusivity_ea_j_per_mol, spm.t_ref_k, temp_k),
            m_ref: p.m_ref * arrhenius(p.reaction_ea_j_per_mol, spm.t_ref_k, temp_k)
                / eff_r0_factor,
            // The same `3·ε_s/R_p` [`crate::spm::Geometry`] folds into a total area. Here
            // it stays *per unit electrode volume*, because a DFN spreads the reaction
            // over x rather than over one lumped particle.
            a_s: 3.0 * p.active_volume_fraction / p.particle_radius_m,
            sigma_eff: d.solid_conductivity_s_per_m
                * powx(p.active_volume_fraction, d.bruggeman_electrode),
        };
        let (neg, pos) = (
            side(&spm.negative, &dfn.negative),
            side(&spm.positive, &dfn.positive),
        );
        let oc = &spm.overcharge;
        Sides {
            kappa: geometric_capacity_ah(&spm.negative, Geometry::of(spm, &spm.negative))
                / eff_capacity_ah,
            full: Edge::at(
                &neg,
                (1.0 - SURFACE_EDGE) * spm.negative.c_max_mol_per_m3,
                temp_k,
                spm.t_ref_k,
            ),
            empty: Edge::at(
                &pos,
                SURFACE_EDGE * spm.positive.c_max_mol_per_m3,
                temp_k,
                spm.t_ref_k,
            ),
            overcharge: oc,
            deposition: PlatingParams {
                rate_constant_m_per_s: oc.deposition_rate_constant_m_per_s,
                transfer_coefficient: oc.deposition_transfer_coefficient,
                dead_share: 0.0,
                short_hazard_per_dead_ah: 0.0,
            },
            neg,
            pos,
            r_contact: spm.contact_resistance_ohm * eff_r0_factor,
            area_m2: spm.electrode_area_m2,
            temp_k,
            t_ref_k: spm.t_ref_k,
            sei: spm.sei.as_ref(),
        }
    }

    fn side(&self, region: Region) -> Option<&Side<'a>> {
        match region {
            Region::Neg => Some(&self.neg),
            Region::Pos => Some(&self.pos),
            Region::Sep => None,
        }
    }
}

/// Arrhenius correction `exp(Ea/R · (1/T_ref − 1/T))`. Exactly `1.0` for `Ea = 0` without
/// evaluating an exponential, which is the shipped chemistry's diffusivity.
#[must_use]
fn arrhenius(ea_j_per_mol: f64, t_ref_k: f64, temp_k: f64) -> f64 {
    if ea_j_per_mol == 0.0 {
        return 1.0;
    }
    math::exp(ea_j_per_mol / GAS_CONSTANT_J_PER_MOL_K * (1.0 / t_ref_k - 1.0 / temp_k))
}

/// `x^p`, with the exponents the shipped fits actually use evaluated in **pure IEEE-754
/// arithmetic** rather than through `powf`.
///
/// # This choice is load-bearing and was made before any golden was committed
/// [`crate::chem::PowerTerm`]'s own doc records Phase 6's rule: only pure IEEE arithmetic
/// and decimal→`f64` parsing may be committed as an exact-bit assertion, because those are
/// identical on every conforming platform while `exp`, `asinh` and `powf` are not. Nyman's
/// conductivity fit has an `x^1.5` term; evaluated as `x·√x` it is pinnable (`sqrt` is
/// IEEE-exact), evaluated as `powf(1.5)` it is not. Changing the form later would move
/// every DFN golden, so it is fixed here.
///
/// A general exponent still falls through to `powf` — the schema allows one, and a
/// chemistry that uses it simply is not bit-pinnable, which is a property of that
/// chemistry rather than of this function.
#[must_use]
fn powx(x: f64, p: f64) -> f64 {
    if p == 0.0 {
        1.0
    } else if p == 1.0 {
        x
    } else if p == 2.0 {
        x * x
    } else if p == 3.0 {
        x * x * x
    } else if p == 0.5 {
        x.sqrt()
    } else if p == 1.5 {
        x * x.sqrt()
    } else {
        math::powf(x, p)
    }
}

/// A transport fit `Σ aᵢ·x^pᵢ` evaluated at `x = c_e/1000`, the fit's own variable.
#[must_use]
fn eval_terms(terms: &[PowerTerm], x: f64) -> f64 {
    terms
        .iter()
        .map(|t| t.coefficient * powx(x, t.exponent))
        .sum()
}

/// `d/dx` of [`eval_terms`].
///
/// The constant term is special-cased to exactly `0.0` rather than computed. `a·p·x^(p−1)`
/// with `p = 0` is `0 · x^-1`, which at a depleted node is `0 · ∞ = NaN` — and a depleted
/// node is precisely the regime this model exists to represent. Both shipped fits have a
/// constant term.
#[must_use]
fn eval_terms_d(terms: &[PowerTerm], x: f64) -> f64 {
    terms
        .iter()
        .map(|t| {
            if t.exponent == 0.0 {
                0.0
            } else {
                t.coefficient * t.exponent * powx(x, t.exponent - 1.0)
            }
        })
        .sum()
}

/// The affine map `c_surf = c0 + β·j` for one particle, plus the two profiles the state
/// update is reconstructed from by the same linearity.
#[derive(Clone)]
struct Particle {
    /// Surface concentration at `j = 0` \[mol/m³\].
    c0: f64,
    /// Change in surface concentration per unit reaction current density
    /// \[mol/m³ per A/m²\]. Negative: driving lithium out of a surface lowers it.
    beta: f64,
    /// Shell profile after the step at `j = 0`.
    prof0: Vec<f64>,
    /// Shell profile after the step at `j = 1 A/m²` — the other end of the affine map.
    prof1: Vec<f64>,
    /// The reaction current \[A/m²\] that takes the surface to its charge edge over the step
    /// ([`Edge`]), never one that would take it back from past there.
    j_edge: f64,
    /// The `φ_s − φ_e` \[V\] at which Butler–Volmer carries [`Self::j_edge`] in an electrolyte at
    /// [`C_E_HELD_BOUND`], no film: on the inside of the real one at any lower concentration,
    /// so a node on the inside of this is not held. It spares [`System::held`] its `asinh`.
    w_bound: f64,
}

/// The electrolyte concentration \[mol/m³\] [`Particle::w_bound`] is taken at: ten times the
/// shipped cells' nominal. A bound for a shortcut, not physics — past it the shortcut is not
/// taken.
const C_E_HELD_BOUND: f64 = 1.0e4;

/// Build one particle's affine surface map by solving the **same** backward-Euler system
/// twice, at two values of the local reaction current. Exact, because that system is
/// linear in the flux.
///
/// `kappa` is the capacity scale: the molar flux a unit reaction current density produces
/// is `κ/F`, not `1/F`, which is the whole of how manufacturing scatter,
/// [`crate::Fault::WeakCell`] and aging's `soh_capacity` reach a porous-electrode cell.
fn particle_map(c_old: &[f64], sides: &Sides<'_>, region: Region, dt: f64) -> Particle {
    let (side, edge, neg) = match region {
        Region::Pos => (&sides.pos, &sides.empty, false),
        Region::Neg | Region::Sep => (&sides.neg, &sides.full, true),
    };
    let (e, d_s, kappa) = (side.p, side.d_s, sides.kappa);
    let r_p = e.particle_radius_m;
    let mut prof0 = c_old.to_vec();
    diffuse(&mut prof0, r_p, d_s, 0.0, dt);
    let flux_unit = kappa / FARADAY_C_PER_MOL;
    let mut prof1 = c_old.to_vec();
    diffuse(&mut prof1, r_p, d_s, flux_unit, dt);
    let surf0 = c_surface(&prof0, r_p, d_s, 0.0);
    let surf1 = c_surface(&prof1, r_p, d_s, flux_unit);
    let beta = surf1 - surf0;
    let j_edge = (edge.c - surf0) / beta;
    let j_edge = if neg {
        j_edge.min(0.0)
    } else {
        j_edge.max(0.0)
    };
    let x = j_edge / (2.0 * edge.i0 * C_E_HELD_BOUND.sqrt());
    Particle {
        c0: surf0,
        beta,
        j_edge,
        w_bound: edge.u + math::asinh(x) / side.bv_scale(sides.temp_k),
        prof0,
        prof1,
    }
}

/// Per-node electrolyte properties and their concentration derivatives, evaluated once per
/// residual or Jacobian assembly.
#[derive(Clone, Copy, Default)]
struct Transport {
    /// Concentration after the lookup floor \[mol/m³\].
    ce: f64,
    /// `1.0` while the floor is not biting, `0.0` while it is — the derivative of the
    /// clamped concentration with respect to the stored one.
    live: f64,
    /// Effective diffusivity \[m²/s\].
    d: f64,
    /// `∂d/∂c_e`.
    dd: f64,
    /// Effective ionic conductivity \[S/m\], after its own floor.
    k: f64,
    /// `∂k/∂c_e`.
    dk: f64,
    /// Diffusional conductivity `κ_D` \[A/m\].
    kd: f64,
    /// `∂κ_D/∂c_e`.
    dkd: f64,
}

/// Everything fixed for the duration of one step's solve.
struct System<'a> {
    grid: &'a Grid,
    dfn: &'a DfnParams,
    sides: &'a Sides<'a>,
    parts_neg: &'a [Particle],
    parts_pos: &'a [Particle],
    c_e_old: &'a [f64],
    dt: f64,
    /// Applied current density \[A/m²\], discharge-positive.
    i_app: f64,
    /// `2·R·T/F·(1 − t₊)·(1 + ∂ln f/∂ln c)`, the coefficient of the diffusional
    /// conductivity. Pulled out because it is the same at every node.
    kd_coef: f64,
    /// The negative's SEI film, on a cell that grows one.
    film: Option<Film<'a>>,
    /// The electrolyte's temperature ratios at this step's temperature, on a chemistry
    /// that states `[dfn.electrolyte_temperature]`; `None` leaves [`Self::transport`] on
    /// the concentration fits alone, by the arithmetic it had before Phase 11.
    electrolyte: Option<ElectrolyteRatio>,
    /// The plating reaction, on a cell that runs it; `None` leaves every row exactly the
    /// arithmetic it had before Phase 12.
    plating: Option<Plating<'a>>,
    /// Whether the step can reach a charge edge or an outlet at all ([`reaches_edges`]); where
    /// it cannot, every row is the arithmetic it had before Phase 13.
    edges: bool,
    /// Write each Butler–Volmer row solved for the potential instead of the current: the same
    /// root by a road that is monotone near a charge edge. See [`solve`].
    potential_rows: bool,
    /// The metal deposited past full per negative node at the start of the step
    /// \[mol/m²\], on a cell that runs no plating reaction ([`DfnState::metal_mol_m2`]).
    metal: &'a [f64],
}

/// One cell's plating reaction as a solve sees it: the chemistry's law and the reversible
/// inventory the step starts from, which caps stripping.
#[derive(Clone, Copy)]
struct Plating<'a> {
    params: &'a PlatingParams,
    /// Reversible plated lithium per negative node at the start of the step \[mol/m²\].
    reversible_mol_m2: &'a [f64],
}

impl<'a> Plating<'a> {
    /// The reaction of the cell `s`, or `None` on a cell that runs none or a chemistry with
    /// no `[dfn.plating]` (which [`crate::Pack::new`] refuses together).
    fn of(s: &'a DfnState, dfn: &'a DfnParams) -> Option<Plating<'a>> {
        Some(Plating {
            params: dfn.plating.as_ref()?,
            reversible_mol_m2: &s.plating.as_ref()?.reversible_mol_m2,
        })
    }
}

/// The plating current density at one negative node and its derivatives: `j` \[A/m² of
/// interface, discharge-positive, so plating is negative\], `∂j/∂η` and `∂j/∂c_e`.
#[derive(Clone, Copy, Default)]
struct PlatingRate {
    j: f64,
    dj_deta: f64,
    dj_dce: f64,
    /// `∂j/∂q` \[A/mol\]: `F/dt` where the stripping cap binds on a node holding lithium,
    /// `0` everywhere else. `q` is not an unknown of the solve, so only the sub-stepped
    /// tangent reads it ([`march`]).
    dj_dq: f64,
}

/// The plating law at overpotential `eta` = `φ_s − φ_e` against lithium \[V\], electrolyte
/// `ce` \[mol/m³, already floored\] with `live` its floor's derivative, over a step of `dt`
/// seconds from a node holding `q` mol/m² of reversible lithium.
///
/// `j = F·k·c_e·[exp((1 − α)·f·η) − exp(−α·f·η)]` in this file's discharge-positive sign:
/// negative (plating) past 0 V, positive (stripping) above it — and stripping is capped at
/// `F·q/dt`, the whole reversible inventory over the step, so a node holding none strips
/// nothing and a fresh graphite above 0 V does nothing at all. The cap is a kink, as the
/// reversal's edge is; past it the rate no longer moves with `η` or `c_e`.
#[must_use]
fn plating_rate(
    pl: &PlatingParams,
    eta: f64,
    ce: f64,
    live: f64,
    q: f64,
    dt: f64,
    temp_k: f64,
) -> PlatingRate {
    let f = FARADAY_C_PER_MOL / (GAS_CONSTANT_J_PER_MOL_K * temp_k);
    let alpha = pl.transfer_coefficient;
    let k_f = FARADAY_C_PER_MOL * pl.rate_constant_m_per_s;
    let e_plate = math::exp(-alpha * f * eta);
    let e_strip = math::exp((1.0 - alpha) * f * eta);
    let j = k_f * ce * (e_strip - e_plate);
    let cap = FARADAY_C_PER_MOL * q.max(0.0) / dt;
    if j > cap {
        return PlatingRate {
            j: cap,
            dj_deta: 0.0,
            dj_dce: 0.0,
            dj_dq: if q > 0.0 { FARADAY_C_PER_MOL / dt } else { 0.0 },
        };
    }
    PlatingRate {
        j,
        dj_deta: k_f * ce * f * ((1.0 - alpha) * e_strip + alpha * e_plate),
        dj_dce: k_f * (e_strip - e_plate) * live,
        dj_dq: 0.0,
    }
}

/// One cell's SEI film as a solve sees it: a resistance per unit interface at each negative
/// node, in series with that node's reaction.
#[derive(Clone, Copy)]
struct Film<'a> {
    /// Thickness per negative node \[m\] — [`DfnState::film_thickness_m`].
    l_m: &'a [f64],
    /// The fresh film's thickness \[m\]; only growth past it adds resistance.
    l0_m: f64,
    /// The film's resistivity \[Ω·m\].
    rho_ohm_m: f64,
}

impl<'a> Film<'a> {
    /// The film of the cell `s`, or `None` on a cell that grows none or a chemistry without
    /// `[spm.sei]` (which [`crate::Pack::new`] refuses together).
    fn of(s: &'a DfnState, sides: &Sides<'a>) -> Option<Film<'a>> {
        let (l_m, sei) = (s.film_thickness_m.as_deref()?, sides.sei?);
        Some(Film {
            l_m,
            l0_m: sei.initial_thickness_m,
            rho_ohm_m: sei.resistivity_ohm_m,
        })
    }

    /// Resistance \[Ω·m², per unit of particle interface\] the film's growth has put in front
    /// of negative node `node`, `ρ·(L − L0)`: growth only, for the reason
    /// [`crate::spm::film_resistance_ohm`] gives. `0.0` past the end of a corrupt state's
    /// list, so a hand-edited snapshot cannot index off it.
    fn r_area(&self, node: usize) -> f64 {
        self.l_m
            .get(node)
            .map_or(0.0, |l| self.rho_ohm_m * (l - self.l0_m))
    }
}

/// The chemistry's electrolyte temperature ratios at `temp_k`, or `None` without the section.
fn electrolyte_ratio(dfn: &DfnParams, temp_k: f64) -> Option<ElectrolyteRatio> {
    dfn.electrolyte_temperature
        .as_ref()
        .map(|et| ElectrolyteRatio::at(et, temp_k))
}

/// `2·R·T/F·(1 − t₊)·(1 + ∂ln f/∂ln c)`: the coefficient turning an ionic conductivity
/// into a diffusional one. The same at every node, so it is computed once per step.
#[must_use]
fn kd_coef(dfn: &DfnParams, temp_k: f64) -> f64 {
    2.0 * GAS_CONSTANT_J_PER_MOL_K * temp_k / FARADAY_C_PER_MOL
        * (1.0 - dfn.transference_number)
        * dfn.thermodynamic_factor
}

impl<'a> System<'a> {
    /// The particle at node `i`, or `None` in the separator.
    fn particle(&self, i: usize) -> Option<&Particle> {
        match self.grid.region(i) {
            Region::Neg => self.parts_neg.get(i),
            Region::Pos => self.parts_pos.get(i - self.grid.first_pos()),
            Region::Sep => None,
        }
    }

    /// Electrolyte properties at one node.
    fn transport(&self, c: f64, i: usize) -> Transport {
        let floored = c < C_E_FLOOR_MOL_PER_M3;
        let ce = if floored { C_E_FLOOR_MOL_PER_M3 } else { c };
        let live = if floored { 0.0 } else { 1.0 };
        let bg = self.grid.bg[i];
        let x = ce / 1000.0;
        // The fits are in `x = c_e/1000`, so every derivative picks up a 1/1000.
        //
        // With a temperature section each fit is multiplied by its ratio, `F(x, T)`, and its
        // derivative takes the product rule: `(f·F)' = f'·F + f·F'`.
        let (d, dd, k_raw, dk_raw) = match &self.electrolyte {
            None => (
                eval_terms(&self.dfn.electrolyte_diffusivity_terms, x) * bg,
                eval_terms_d(&self.dfn.electrolyte_diffusivity_terms, x) * bg * live / 1000.0,
                eval_terms(&self.dfn.electrolyte_conductivity_terms, x) * bg,
                eval_terms_d(&self.dfn.electrolyte_conductivity_terms, x),
            ),
            Some(r) => {
                let (fd, fd_x) = r.diffusivity(x);
                let (fk, fk_x) = r.conductivity(x);
                let (d0, d0_x) = (
                    eval_terms(&self.dfn.electrolyte_diffusivity_terms, x),
                    eval_terms_d(&self.dfn.electrolyte_diffusivity_terms, x),
                );
                let (k0, k0_x) = (
                    eval_terms(&self.dfn.electrolyte_conductivity_terms, x),
                    eval_terms_d(&self.dfn.electrolyte_conductivity_terms, x),
                );
                (
                    d0 * fd * bg,
                    (d0_x * fd + d0 * fd_x) * bg * live / 1000.0,
                    k0 * fk * bg,
                    k0_x * fk + k0 * fk_x,
                )
            }
        };
        let k_floored = k_raw < KAPPA_FLOOR_S_PER_M;
        let k = if k_floored {
            KAPPA_FLOOR_S_PER_M
        } else {
            k_raw
        };
        let dk = if k_floored {
            0.0
        } else {
            dk_raw * bg * live / 1000.0
        };
        Transport {
            ce,
            live,
            d,
            dd,
            k,
            dk,
            kd: k * self.kd_coef,
            dkd: dk * self.kd_coef,
        }
    }

    /// Every node's transport properties for one unknown vector.
    fn transports(&self, u: &[f64], out: &mut Vec<Transport>) {
        out.clear();
        for i in 0..self.grid.n() {
            out.push(self.transport(u[NVAR * i + CE], i));
        }
    }

    /// Harmonic (series) face value between nodes `i` and `i+1` for a per-node property.
    ///
    /// Series rather than arithmetic so that the porosity jump at a separator interface is
    /// handled conservatively: it is two resistances in series, which is what a flux
    /// crossing the face actually sees.
    fn face(&self, p_lo: f64, p_hi: f64, i: usize) -> f64 {
        let h = &self.grid.h;
        1.0 / (h[i] / (2.0 * p_lo.max(1.0e-300)) + h[i + 1] / (2.0 * p_hi.max(1.0e-300)))
    }

    /// `∂face/∂p` on each side, given the face value itself.
    fn face_sens(&self, f: f64, p_lo: f64, p_hi: f64, i: usize) -> (f64, f64) {
        let h = &self.grid.h;
        let lo = p_lo.max(1.0e-300);
        let hi = p_hi.max(1.0e-300);
        (
            f * f * h[i] / (2.0 * lo * lo),
            f * f * h[i + 1] / (2.0 * hi * hi),
        )
    }

    /// The plating current at node `i` and `∂η/∂j` (`−r_film`), or `None` on a cell with no
    /// reaction and at every node outside the negative electrode — a branch rather than a
    /// zero, so a cell without the reaction adds nothing to any row, not even `+0.0`.
    ///
    /// The overpotential is the node's `φ_s − φ_e` less the film's drop where the cell grows
    /// one: the drop the **intercalation** current makes, `j·r_film`, the one
    /// [`Self::kinetics`] reads. Plating's own current through the film is left out, which
    /// keeps this an explicit function of the node's unknowns; the error is `j_pl·r_film`,
    /// bounded by plating's share of the current (`docs/plans/phase-12-slice-b-reaction.md`).
    fn plating(&self, u: &[f64], t: &Transport, i: usize) -> Option<(PlatingRate, f64)> {
        let pl = self.plating?;
        if self.grid.region(i) != Region::Neg {
            return None;
        }
        let r_film = self.film.map_or(0.0, |f| f.r_area(i));
        let eta = u[NVAR * i + PHIS] - u[NVAR * i + PHIE] - u[NVAR * i + JJ] * r_film;
        let q = pl.reversible_mol_m2.get(i).copied().unwrap_or(0.0);
        Some((
            plating_rate(pl.params, eta, t.ce, t.live, q, self.dt, self.sides.temp_k),
            -r_film,
        ))
    }

    /// Whether the unknowns push node `i` past its particle's charge edge: `Some((j_e, w_e,
    /// ∂w_e/∂c_e))` with `j_e` the reaction current \[A/m²\] that takes its surface exactly to
    /// the edge over the step and `w_e` the `φ_s − φ_e` at which Butler–Volmer carries it.
    ///
    /// Read off the node's **potential**, not its surface: short of `w_e` the Butler–Volmer row
    /// keeps the surface inside by itself, past it the row is `j = j_e`, and the two meet at
    /// `w_e`. So the current is continuous, and a rest or a discharge, which moves `w` back,
    /// finds the ordinary reaction there with a finite exchange current: "no reaction" is not a
    /// root, which is what the taper of `docs/plans/dfn-cold-hold.md` failed on.
    fn held(&self, u: &[f64], t: &Transport, i: usize) -> Option<(f64, f64, f64)> {
        if !self.edges {
            return None;
        }
        let w = u[NVAR * i + PHIS] - u[NVAR * i + PHIE];
        let (part, edge, neg) = match self.grid.region(i) {
            Region::Neg => (self.parts_neg.get(i)?, &self.sides.full, true),
            Region::Pos => (
                self.parts_pos.get(i - self.grid.first_pos())?,
                &self.sides.empty,
                false,
            ),
            Region::Sep => return None,
        };
        let inside = if neg {
            w >= part.w_bound
        } else {
            w <= part.w_bound
        };
        if inside && t.ce <= C_E_HELD_BOUND {
            return None;
        }
        let j_e = part.j_edge;
        let side = self.sides.side(self.grid.region(i))?;
        let x = j_e / (2.0 * edge.i0 * t.ce.sqrt());
        let scale = side.bv_scale(self.sides.temp_k);
        let r_film = self.film.filter(|_| neg).map_or(0.0, |f| f.r_area(i));
        let w_e = edge.u + math::asinh(x) / scale + j_e * r_film;
        let past = if neg { w < w_e } else { w > w_e };
        past.then(|| {
            (
                j_e,
                w_e,
                -x / (2.0 * t.ce * scale * (1.0 + x * x).sqrt()) * t.live,
            )
        })
    }

    /// The current a node's interface carries **beside intercalation** and `∂η/∂j`, or `None`
    /// where it carries none — a branch rather than a zero, so a cell inside its window adds
    /// nothing to any row.
    ///
    /// * At the negative of a cell on the plating reaction: [`Self::plating`], always.
    /// * At the negative of any other: the deposition law of `[spm.overcharge]`, at a node held
    ///   at its edge or holding metal, counted from the lower of lithium's 0 V and the node's
    ///   own `w_e` (the owner's reference, [`crate::spm`]'s `negative_potential`), so it starts
    ///   from zero where intercalation stops.
    /// * At the positive: the electrolyte's oxidation, exactly nothing up to its onset.
    fn outlet(&self, u: &[f64], t: &Transport, i: usize) -> Option<(PlatingRate, f64)> {
        if !self.edges {
            return self.plating(u, t, i);
        }
        match self.grid.region(i) {
            Region::Sep => None,
            Region::Neg if self.plating.is_some() => self.plating(u, t, i),
            Region::Neg => {
                let q = self.metal.get(i).copied().unwrap_or(0.0);
                let held = self.held(u, t, i);
                if held.is_none() && q <= 0.0 {
                    return None;
                }
                let w = u[NVAR * i + PHIS] - u[NVAR * i + PHIE];
                let (from, dfrom_dce) = match held {
                    Some((_, w_e, dw)) if w_e < 0.0 => (w_e, dw),
                    _ => (0.0, 0.0),
                };
                let mut p = plating_rate(
                    &self.sides.deposition,
                    w - from,
                    t.ce,
                    t.live,
                    q,
                    self.dt,
                    self.sides.temp_k,
                );
                // Short of its edge a node only strips: the metal is the edge's outlet.
                if held.is_none() && p.j < 0.0 {
                    return None;
                }
                p.dj_dce -= p.dj_deta * dfrom_dce;
                Some((p, 0.0))
            }
            Region::Pos => {
                let oc = self.sides.overcharge;
                let eta = u[NVAR * i + PHIS] - u[NVAR * i + PHIE] - oc.oxidation_onset_v;
                if eta.is_nan() || eta <= 0.0 {
                    return None;
                }
                let f = oc.oxidation_transfer_coefficient * FARADAY_C_PER_MOL
                    / (GAS_CONSTANT_J_PER_MOL_K * self.sides.temp_k);
                let e = math::exp_m1(f * eta);
                let i0 = oc.oxidation_exchange_a_per_m2;
                Some((
                    PlatingRate {
                        j: i0 * (e - f * eta),
                        dj_deta: i0 * f * e,
                        dj_dce: 0.0,
                        dj_dq: 0.0,
                    },
                    0.0,
                ))
            }
        }
    }

    /// Butler–Volmer pieces at one electrode node: the exchange current, the sinh
    /// argument, and the surface concentration the kinetics saw.
    fn kinetics(&self, u: &[f64], t: &Transport, i: usize) -> Kinetics {
        // Unreachable in the separator: every caller checks the region first.
        let Some(side) = self.sides.side(self.grid.region(i)) else {
            return Kinetics::default();
        };
        let Some(part) = self.particle(i) else {
            return Kinetics::default();
        };
        let c_max = side.p.c_max_mol_per_m3;
        let j = u[NVAR * i + JJ];
        let cs_raw = part.c0 + part.beta * j;
        // `i_0 ∝ √(c_s·(c_max − c_s))` is real only inside `(0, c_max)`, and an overdriven
        // cell can put a *surface* concentration outside it for a step. The state itself is
        // never clamped. Unlike `spm::clamp_surface`, whose shape this borrows, the width
        // here is physics rather than a NaN guard: see [`SURFACE_EDGE_FRACTION`], which is
        // where that difference and the measurement behind it are written down.
        let lo = SURFACE_EDGE_FRACTION * c_max;
        let hi = (1.0 - SURFACE_EDGE_FRACTION) * c_max;
        let clamped = cs_raw < lo || cs_raw > hi;
        let cs = cs_raw.clamp(lo, hi);
        let prod = cs * (c_max - cs);
        let i0 = side.m_ref * (t.ce * prod).sqrt();
        let eta = u[NVAR * i + PHIS]
            - u[NVAR * i + PHIE]
            - ocp_at(side.p, cs / c_max, self.sides.temp_k, self.sides.t_ref_k);
        // The SEI film's ohmic drop, `j·ρ·(L − L0)`, between the solid and the reaction — at a
        // negative node of a cell that grows a film, and nowhere else. PyBaMM's DFN puts it
        // here too. Branched rather than added as a zero, so a film-less cell's arithmetic is
        // untouched.
        let (eta, r_film) = match self.film.filter(|_| self.grid.region(i) == Region::Neg) {
            Some(f) => {
                let r = f.r_area(i);
                (eta - j * r, r)
            }
            None => (eta, 0.0),
        };
        let scale = side.p.charge_transfer_alpha * FARADAY_C_PER_MOL
            / (GAS_CONSTANT_J_PER_MOL_K * self.sides.temp_k);
        Kinetics {
            i0,
            arg: scale * eta,
            scale,
            r_film,
            // A clamped surface no longer moves with `j`, so every derivative through it
            // is zero — the branch the analytic Jacobian takes and a central difference
            // straddles.
            dcs_dj: if clamped { 0.0 } else { part.beta },
            cs_live: if clamped { 0.0 } else { 1.0 },
            // d(√(c_e·c_s·(c_max − c_s)))/dc_s, factored through `i0` itself.
            di0_dcs: if prod > 0.0 {
                i0 * (c_max - 2.0 * cs) / (2.0 * prod)
            } else {
                0.0
            },
            di0_dce: if t.ce > 0.0 {
                i0 / (2.0 * t.ce) * t.live
            } else {
                0.0
            },
            docp_dcs: ocp_at_slope(side.p, cs / c_max, self.sides.temp_k, self.sides.t_ref_k)
                / c_max,
        }
    }

    /// Representative current density \[A/m²\] of the step: what [`row_scale`] divides the
    /// charge and reaction rows by, and what makes a potential row commensurate with them.
    fn i_ref(&self) -> f64 {
        self.i_app.abs().max(1.0)
    }

    /// The full residual vector. Together with [`Self::jacobian`] this is the only place
    /// the physics lives, and the two are written against the same equations in the same
    /// order so a reader can check them against each other line by line.
    fn residual(&self, u: &[f64], tr: &[Transport], r: &mut [f64]) {
        let g = self.grid;
        let n = g.n();
        let t_plus = self.dfn.transference_number;
        let c = |i: usize| u[NVAR * i + CE];
        let phie = |i: usize| u[NVAR * i + PHIE];
        let phis = |i: usize| u[NVAR * i + PHIS];
        let jr = |i: usize| u[NVAR * i + JJ];

        for i in 0..n {
            // Every reaction the node's interface carries: intercalation, plating where the cell
            // runs it, and past full the deposition and the oxidation.
            let jt = match self.outlet(u, &tr[i], i) {
                Some((p, _)) => jr(i) + p.j,
                None => jr(i),
            };
            // --- electrolyte mass. `q` is the diffusive flux across a face; both current
            // collectors are no-flux.
            let q_l = if i == 0 {
                0.0
            } else {
                -self.face(tr[i - 1].d, tr[i].d, i - 1) * (c(i) - c(i - 1))
            };
            let q_r = if i == n - 1 {
                0.0
            } else {
                -self.face(tr[i].d, tr[i + 1].d, i) * (c(i + 1) - c(i))
            };
            r[NVAR * i + CE] = g.eps_e[i] * g.h[i] * (c(i) - self.c_e_old[i]) / self.dt
                + (q_r - q_l)
                - g.a_s[i] * (1.0 - t_plus) * jt / FARADAY_C_PER_MOL * g.h[i];

            // --- electrolyte charge. `i_e = −κ·∂φ_e/∂x + κ_D·∂ln c_e/∂x`, zero at both
            // collectors.
            let ie = |a: usize| {
                let b = a + 1;
                -self.face(tr[a].k, tr[b].k, a) * (phie(b) - phie(a))
                    + self.face(tr[a].kd, tr[b].kd, a) * (math::ln(tr[b].ce) - math::ln(tr[a].ce))
            };
            let ie_l = if i == 0 { 0.0 } else { ie(i - 1) };
            let ie_r = if i == n - 1 { 0.0 } else { ie(i) };
            r[NVAR * i + PHIE] = (ie_r - ie_l) - g.a_s[i] * jt * g.h[i];
        }
        // Gauge: the `(φ_e, φ_s)` system is Neumann everywhere and singular by exactly one
        // global shift, so one redundant charge row is replaced by a datum.
        r[PHIE] = phie(0);

        // --- solid charge and Butler–Volmer.
        let last_neg = g.n_n.wrapping_sub(1);
        let first_pos = g.first_pos();
        for i in 0..n {
            if self.sides.side(g.region(i)).is_none() {
                r[NVAR * i + PHIS] = phis(i);
                r[NVAR * i + JJ] = jr(i);
                continue;
            }
            // `i_s = −σ·∂φ_s/∂x`, carrying the whole applied current at the two collectors
            // and nothing at either face onto the separator. The order of these tests
            // matters: at `n_n == 1` the single negative node is both node 0 and
            // `last_neg`, and it must take the collector on its left and the separator on
            // its right.
            let is = |a: usize| -self.face(g.sigma[a], g.sigma[a + 1], a) * (phis(a + 1) - phis(a));
            let is_l = if i == 0 {
                self.i_app
            } else if i == first_pos {
                0.0
            } else {
                is(i - 1)
            };
            let is_r = if i == n - 1 {
                self.i_app
            } else if i == last_neg {
                0.0
            } else {
                is(i)
            };
            // The solid carries every reaction; the particle (the Butler–Volmer row
            // below) sees intercalation alone.
            let jt = match self.outlet(u, &tr[i], i) {
                Some((p, _)) => jr(i) + p.j,
                None => jr(i),
            };
            r[NVAR * i + PHIS] = (is_r - is_l) + g.a_s[i] * jt * g.h[i];

            if let Some((j_e, ..)) = self.held(u, &tr[i], i) {
                r[NVAR * i + JJ] = jr(i) - j_e;
                continue;
            }
            let k = self.kinetics(u, &tr[i], i);
            r[NVAR * i + JJ] = if self.potential_rows {
                self.i_ref() * (math::asinh(jr(i) / (2.0 * k.i0)) - k.arg)
            } else {
                jr(i) - 2.0 * k.i0 * math::sinh(k.arg)
            };
        }
    }

    /// The analytic Jacobian of [`Self::residual`], assembled straight into band storage.
    fn jacobian(&self, u: &[f64], tr: &[Transport], band: &mut Band) {
        let g = self.grid;
        let n = g.n();
        let t_plus = self.dfn.transference_number;
        let c = |i: usize| u[NVAR * i + CE];
        let phie = |i: usize| u[NVAR * i + PHIE];
        band.clear();

        for i in 0..n {
            let row_ce = NVAR * i + CE;
            let row_pe = NVAR * i + PHIE;

            // --- electrolyte mass.
            band.add(row_ce, NVAR * i + CE, g.eps_e[i] * g.h[i] / self.dt);
            band.add(
                row_ce,
                NVAR * i + JJ,
                -g.a_s[i] * (1.0 - t_plus) / FARADAY_C_PER_MOL * g.h[i],
            );
            if i + 1 < n {
                // q_r = −F·(c_{i+1} − c_i), F = face(d_i, d_{i+1}).
                let f = self.face(tr[i].d, tr[i + 1].d, i);
                let (df_lo, df_hi) = self.face_sens(f, tr[i].d, tr[i + 1].d, i);
                let dc = c(i + 1) - c(i);
                band.add(row_ce, NVAR * i + CE, f - df_lo * tr[i].dd * dc);
                band.add(row_ce, NVAR * (i + 1) + CE, -f - df_hi * tr[i + 1].dd * dc);
            }
            if i > 0 {
                // −q_l = +F·(c_i − c_{i−1}), F = face(d_{i−1}, d_i).
                let f = self.face(tr[i - 1].d, tr[i].d, i - 1);
                let (df_lo, df_hi) = self.face_sens(f, tr[i - 1].d, tr[i].d, i - 1);
                let dc = c(i) - c(i - 1);
                band.add(row_ce, NVAR * i + CE, f + df_hi * tr[i].dd * dc);
                band.add(row_ce, NVAR * (i - 1) + CE, -f + df_lo * tr[i - 1].dd * dc);
            }

            // --- the outlets' share of the reaction (plating, deposition, oxidation) in both
            // electrolyte rows. Row 0's is overwritten by the gauge below, as intercalation's is.
            if let Some((p, deta_dj)) = self.outlet(u, &tr[i], i) {
                for (row, w) in [
                    (
                        row_ce,
                        -g.a_s[i] * (1.0 - t_plus) / FARADAY_C_PER_MOL * g.h[i],
                    ),
                    (row_pe, -g.a_s[i] * g.h[i]),
                ] {
                    band.add(row, NVAR * i + PHIS, w * p.dj_deta);
                    band.add(row, NVAR * i + PHIE, -w * p.dj_deta);
                    band.add(row, NVAR * i + JJ, w * p.dj_deta * deta_dj);
                    band.add(row, NVAR * i + CE, w * p.dj_dce);
                }
            }
            // --- electrolyte charge. Row 0 is the gauge and is written after this loop.
            band.add(row_pe, NVAR * i + JJ, -g.a_s[i] * g.h[i]);
            // `sign` is +1 for the right-hand face (which enters as `+i_e`) and −1 for the
            // left-hand one, so one body serves both.
            for (a, sign) in [(i, 1.0_f64), (i.wrapping_sub(1), -1.0)] {
                if sign > 0.0 && i + 1 >= n {
                    continue;
                }
                if sign < 0.0 && i == 0 {
                    continue;
                }
                let b = a + 1;
                let kf = self.face(tr[a].k, tr[b].k, a);
                let (dk_lo, dk_hi) = self.face_sens(kf, tr[a].k, tr[b].k, a);
                let kdf = self.face(tr[a].kd, tr[b].kd, a);
                let (dkd_lo, dkd_hi) = self.face_sens(kdf, tr[a].kd, tr[b].kd, a);
                let dphi = phie(b) - phie(a);
                let dln = math::ln(tr[b].ce) - math::ln(tr[a].ce);
                band.add(row_pe, NVAR * a + PHIE, sign * kf);
                band.add(row_pe, NVAR * b + PHIE, -sign * kf);
                band.add(
                    row_pe,
                    NVAR * a + CE,
                    sign * (-dk_lo * tr[a].dk * dphi + dkd_lo * tr[a].dkd * dln
                        - kdf * tr[a].live / tr[a].ce),
                );
                band.add(
                    row_pe,
                    NVAR * b + CE,
                    sign * (-dk_hi * tr[b].dk * dphi
                        + dkd_hi * tr[b].dkd * dln
                        + kdf * tr[b].live / tr[b].ce),
                );
            }
        }
        // The gauge row replaces everything written into row `PHIE` above.
        band.zero_row(PHIE);
        band.add(PHIE, PHIE, 1.0);

        // --- solid charge and Butler–Volmer.
        let last_neg = g.n_n.wrapping_sub(1);
        let first_pos = g.first_pos();
        // Indexed rather than iterated: the body reaches `g.sigma` at `i − 1` and `i + 1`
        // as well as at `i`, so an enumeration over one of them would only move the
        // arithmetic rather than remove it.
        #[allow(clippy::needless_range_loop)]
        for i in 0..n {
            let row_ps = NVAR * i + PHIS;
            let row_j = NVAR * i + JJ;
            if self.sides.side(g.region(i)).is_none() {
                band.add(row_ps, NVAR * i + PHIS, 1.0);
                band.add(row_j, NVAR * i + JJ, 1.0);
                continue;
            }
            band.add(row_ps, NVAR * i + JJ, g.a_s[i] * g.h[i]);
            if let Some((p, deta_dj)) = self.outlet(u, &tr[i], i) {
                let w = g.a_s[i] * g.h[i];
                band.add(row_ps, NVAR * i + PHIS, w * p.dj_deta);
                band.add(row_ps, NVAR * i + PHIE, -w * p.dj_deta);
                band.add(row_ps, NVAR * i + JJ, w * p.dj_deta * deta_dj);
                band.add(row_ps, NVAR * i + CE, w * p.dj_dce);
            }
            // Mirrors the residual's branch structure exactly; a collector face carries a
            // constant and so contributes nothing here.
            if !(i == 0 || i == first_pos) {
                let s = self.face(g.sigma[i - 1], g.sigma[i], i - 1);
                band.add(row_ps, NVAR * (i - 1) + PHIS, -s);
                band.add(row_ps, NVAR * i + PHIS, s);
            }
            if !(i == n - 1 || i == last_neg) {
                let s = self.face(g.sigma[i], g.sigma[i + 1], i);
                band.add(row_ps, NVAR * i + PHIS, s);
                band.add(row_ps, NVAR * (i + 1) + PHIS, -s);
            }

            if self.held(u, &tr[i], i).is_some() {
                band.add(row_j, NVAR * i + JJ, 1.0);
                continue;
            }
            let k = self.kinetics(u, &tr[i], i);
            if self.potential_rows {
                // r_j = i_ref·[asinh(x) − scale·η], x = j/(2·i0(c_e, c_s(j)))
                let i_ref = self.i_ref();
                let x = u[NVAR * i + JJ] / (2.0 * k.i0);
                let g = i_ref / (1.0 + x * x).sqrt();
                let deta_dj = -k.docp_dcs * k.dcs_dj - k.r_film;
                band.add(row_j, NVAR * i + PHIS, -i_ref * k.scale);
                band.add(row_j, NVAR * i + PHIE, i_ref * k.scale);
                band.add(row_j, NVAR * i + CE, -g * x * k.di0_dce / k.i0);
                band.add(
                    row_j,
                    NVAR * i + JJ,
                    g * (0.5 - x * k.di0_dcs * k.dcs_dj) / k.i0 - i_ref * k.scale * deta_dj,
                );
                continue;
            }
            let sh = math::sinh(k.arg);
            let ch = math::cosh(k.arg);
            // r_j = j − 2·i0(c_e, c_s(j))·sinh(scale·η(φ_s, φ_e, c_s(j)))
            band.add(row_j, NVAR * i + PHIS, -2.0 * k.i0 * ch * k.scale);
            band.add(row_j, NVAR * i + PHIE, 2.0 * k.i0 * ch * k.scale);
            band.add(row_j, NVAR * i + CE, -2.0 * k.di0_dce * sh);
            // The film's drop `−j·r_film` is in `η` too; `r_film` is exactly `0.0` on a node
            // with no film, so the subtraction leaves a film-less cell's entry as it was.
            let deta_dj = -k.docp_dcs * k.dcs_dj - k.r_film;
            band.add(
                row_j,
                NVAR * i + JJ,
                1.0 - 2.0 * (k.di0_dcs * k.dcs_dj * sh + k.i0 * ch * k.scale * deta_dj),
            );
        }
    }
}

/// Butler–Volmer pieces at one node, and the derivatives the Jacobian needs.
#[derive(Default)]
struct Kinetics {
    i0: f64,
    /// The sinh argument `α·F·η/(R·T)`.
    arg: f64,
    /// `α·F/(R·T)`.
    scale: f64,
    /// The SEI film's resistance at this node \[Ω·m²\] — `−∂η/∂j` beyond the OCP's share —
    /// and `0.0` wherever there is no film.
    r_film: f64,
    /// `∂c_s/∂j`, exactly `0` past the surface clamp.
    dcs_dj: f64,
    /// `∂c_s/∂c0`: `1` while the surface is inside the clamp, `0` past it. Read only by the
    /// sub-stepped tangent ([`march`]), where a sub-step's start moves with the current.
    cs_live: f64,
    /// `∂i₀/∂c_s`.
    di0_dcs: f64,
    /// `∂i₀/∂c_e`, already carrying the lookup floor's derivative.
    di0_dce: f64,
    /// `∂U/∂c_s` — the OCP table's own segment slope, divided by `c_max`.
    docp_dcs: f64,
}

/// A square band matrix in LAPACK's `dgbtrf` storage, factorised in place.
///
/// Lower and upper half-bandwidths are both [`BAND`], and the extra `BAND` rows above hold
/// the fill-in that row interchanges create. Entry `(i, j)` lives at storage row
/// `2·BAND + i − j`, which keeps a column contiguous and is what makes the pivot swaps
/// index-safe: a swap only ever moves entries within one column.
struct Band {
    m: usize,
    data: Vec<f64>,
    piv: Vec<usize>,
}

impl Band {
    fn new(m: usize) -> Self {
        Self {
            m,
            data: vec![0.0; (3 * BAND + 1) * m],
            piv: vec![0; m],
        }
    }

    fn clear(&mut self) {
        self.data.fill(0.0);
    }

    /// Storage index of `(i, j)`, or `None` if the entry lies outside the band — which for
    /// a correct assembly never happens, and which a debug build asserts.
    fn index(&self, i: usize, j: usize) -> Option<usize> {
        let r = 2 * BAND + i;
        if r < j || r - j > 3 * BAND {
            return None;
        }
        Some((r - j) * self.m + j)
    }

    fn add(&mut self, i: usize, j: usize, v: f64) {
        match self.index(i, j) {
            Some(k) => self.data[k] += v,
            None => debug_assert!(false, "Jacobian entry ({i}, {j}) is outside the band"),
        }
    }

    fn get(&self, i: usize, j: usize) -> f64 {
        self.index(i, j).map_or(0.0, |k| self.data[k])
    }

    fn set(&mut self, i: usize, j: usize, v: f64) {
        if let Some(k) = self.index(i, j) {
            self.data[k] = v;
        }
    }

    fn zero_row(&mut self, i: usize) {
        let lo = i.saturating_sub(BAND);
        for j in lo..(i + 2 * BAND + 1).min(self.m) {
            self.set(i, j, 0.0);
        }
    }

    /// Band LU with partial pivoting. `false` on a singular pivot, which the caller treats
    /// as a failed iteration rather than an error — `step` may not fail.
    fn factor(&mut self) -> bool {
        let m = self.m;
        for j in 0..m {
            let last_row = (j + BAND).min(m - 1);
            let mut p = j;
            let mut best = self.get(j, j).abs();
            for i in (j + 1)..=last_row {
                let v = self.get(i, j).abs();
                if v > best {
                    best = v;
                    p = i;
                }
            }
            if best == 0.0 || !best.is_finite() {
                return false;
            }
            self.piv[j] = p;
            if p != j {
                for jj in j..=(j + 2 * BAND).min(m - 1) {
                    let a = self.get(j, jj);
                    let b = self.get(p, jj);
                    self.set(j, jj, b);
                    self.set(p, jj, a);
                }
            }
            let pivot = self.get(j, j);
            for i in (j + 1)..=last_row {
                let f = self.get(i, j) / pivot;
                if f == 0.0 {
                    continue;
                }
                self.set(i, j, f);
                for jj in (j + 1)..=(j + 2 * BAND).min(m - 1) {
                    let v = self.get(i, jj) - f * self.get(j, jj);
                    self.set(i, jj, v);
                }
            }
        }
        true
    }

    /// Solve `A·x = b` in place, using the factorisation [`Self::factor`] left behind.
    fn solve(&self, b: &mut [f64]) {
        let m = self.m;
        for j in 0..m {
            let p = self.piv[j];
            if p != j {
                b.swap(j, p);
            }
            let last_row = (j + BAND).min(m - 1);
            for i in (j + 1)..=last_row {
                let f = self.get(i, j);
                b[i] -= f * b[j];
            }
        }
        for j in (0..m).rev() {
            b[j] /= self.get(j, j);
            let lo = j.saturating_sub(2 * BAND);
            for i in lo..j {
                b[i] -= self.get(i, j) * b[j];
            }
        }
    }
}

/// Row scaling for the convergence norm: a representative magnitude of each row's own
/// terms. See [`NEWTON_TOL`] for why an unscaled norm would be wrong.
fn row_scale(grid: &Grid, c_e0: f64, i_app: f64, dt: f64) -> Vec<f64> {
    let n = grid.n();
    let i_ref = i_app.abs().max(1.0);
    let mut s = vec![1.0; NVAR * n];
    for i in 0..n {
        s[NVAR * i + CE] = (grid.eps_e[i] * grid.h[i] * c_e0 / dt).max(1.0e-12);
        s[NVAR * i + PHIE] = i_ref;
        s[NVAR * i + PHIS] = i_ref;
        s[NVAR * i + JJ] = i_ref;
    }
    s
}

/// What one cell solve produced.
struct Solved {
    /// Converged (or last) unknown vector.
    u: Vec<f64>,
    /// Terminal voltage \[V\] the solve settled on, contact resistance included.
    v_terminal: f64,
    /// `−dV/di` \[ohms\] at the solved operating point, from the sensitivity solve.
    r_tangent: f64,
    /// Whether [`NEWTON_TOL`] was actually met.
    converged: bool,
    /// The Jacobian at [`Self::u`], factorised — the one the tangent was taken off — or
    /// `None` where the factorisation failed. The sub-stepped tangent ([`march`]) takes one
    /// more back-substitution against it.
    jac: Option<Band>,
}

/// Everything one step's solve needs that is built before it starts: the resolved
/// chemistry, the grid those two imply, and the particle maps, which depend on `dt` but
/// not on the current and so are built once per step rather than once per iteration.
struct StepSetup<'a> {
    sides: &'a Sides<'a>,
    grid: &'a Grid,
    dfn: &'a DfnParams,
    parts_neg: Vec<Particle>,
    parts_pos: Vec<Particle>,
    /// Nominal electrolyte concentration \[mol/m³\], for the residual's row scaling.
    c_e0: f64,
    /// Whether the charge edges and the outlets are in the solve. `false` only where a solve
    /// with them failed ([`solve_or_set_aside`]).
    edges: bool,
}

/// Assemble the per-step, per-`dt` half of a solve's inputs from the cell's state.
///
/// Split out of [`advance`] so that [`probe_at`] builds *exactly* the same setup: a probe
/// at the current the pack finally assigns has to be the same computation `advance` then
/// runs, or the argument that a probe needs no flag channel of its own (see [`probe_at`])
/// would not hold. The caller still builds `sides` and `grid` itself, because it has to
/// check the grid against the state before there is anything to set up.
fn setup_for<'a>(
    s: &DfnState,
    spm: &SpmParams,
    dfn: &'a DfnParams,
    sides: &'a Sides<'a>,
    grid: &'a Grid,
    dt: f64,
) -> StepSetup<'a> {
    let (parts_neg, parts_pos) = particles(s, sides, dt);
    StepSetup {
        sides,
        grid,
        dfn,
        parts_neg,
        parts_pos,
        c_e0: spm.c_e_mol_per_m3,
        edges: true,
    }
}

/// Solve one step of the coupled system at applied current `i` \[A, discharge-positive\].
///
/// Fixed-step backward Euler, damped Newton, analytic banded Jacobian. Never panics and
/// never returns an error: a step that runs out of iterations says so in
/// [`Solved::converged`] and the caller raises a flag.
///
/// # Two retries, both only on a Newton that failed
/// The Newton starts from the last step's converged vector, which is a good guess for a
/// short step and a poor one for a long one: across an hour the electrolyte relaxes and
/// the particles move by a large fraction of their range, and a damped Newton from the
/// start of that can stall. Measured on the shipped LG M50 at a one-hour step: from 98 %
/// a 4 A discharge failed with the cell nowhere near empty, and from a cell just drained
/// to 2.5 V **every** current failed, rest included, while a one-minute step converged.
/// So a failed solve is tried again from better starting points, in order:
///
/// * **in current** — the same step at `i/4`, `i/2`, `3i/4`, then `i`, each started from
///   the last one's answer;
/// * **in step length** — the same current over `dt/8`, `dt/4`, `dt/2`, then `dt` (and
///   again from `dt/64`), each from the last one's answer. A shorter step is a different
///   system — its mass rows divide by its own length — but only its *answer* is carried
///   forward, as a starting guess; the system solved last is always this one.
///
/// Every stage but the last is only a starting point, so a solve that converges does so
/// on exactly the equations it always did. One that converged at the first attempt never
/// reaches either retry, and is bit for bit what it was; one that fails every retry
/// returns its first attempt, as before. What a retry costs is solves on the failing path
/// only — up to fifteen, against the one a converging step pays. After both, the one-hour
/// voltage holds of `docs/plans/dfn-long-step-holds.md`'s sweep converge on all 405 held
/// targets (they failed on 269 before); with the step-length retry alone, three did not.
///
/// # Near a charge edge, the reaction rows are solved for the potential
/// `j = 2·i0(c_s(j))·sinh(scale·η)` has a trap beside its root at a surface a hair short of
/// full that the potential asks to **discharge**: `i0` rises there as the square root of the
/// room left, so the row's residual first falls and then rises with `j`, and a Newton started
/// short of that minimum walks the surface to full, where the exchange current is gone and no
/// root is. Every discharge begun on a full node starts exactly there; it is what stalled the
/// one after a cold hold (`docs/plans/dfn-cold-hold.md`). The same equation as
/// `asinh(j/2·i0) = scale·η` is monotone in `j` on both sides of rest, and has the same root.
///
/// So a step that starts with a node at its charge edge is solved in that form first
/// ([`starts_at_an_edge`]), a charge or a rest that fails with a node there is tried again in
/// it (a discharge driven past empty can leave a node anywhere, and is not this), and every
/// other solve is the arithmetic it always was, bit for bit. The first of those retries starts
/// from the cell at rest ([`rest_guess`]): when the current reverses, the last field has every
/// full node held about a volt from the answer, and a Newton started there creeps across one
/// node's release after another until its iterations run out.
fn solve(s: &DfnState, setup: &StepSetup<'_>, i: f64, dt: f64) -> Solved {
    let near = setup.edges && starts_at_an_edge(s, setup);
    let first = solve_as(s, setup, i, dt, near);
    if first.converged || !i.is_finite() || !setup.edges {
        return first;
    }
    if near || (i <= 0.0 && at_an_edge(setup, &first.u)) {
        let rest = rest_guess(s, setup);
        let from_rest = solve_from(s, setup, i, dt, Some(&rest), true);
        if from_rest.converged {
            return from_rest;
        }
        // A pack's own trial can ask several C of a cell it has just stopped charging: up to it
        // in eighths, each stage from the last one's answer.
        const STAGES: u32 = 8;
        let mut guess = rest;
        for m in 1..=STAGES {
            let i_m = i * f64::from(m) / f64::from(STAGES);
            let r = solve_from(s, setup, i_m, dt, Some(&guess), true);
            if !r.converged {
                break;
            }
            if m == STAGES {
                return r;
            }
            guess = r.u;
        }
        let other = solve_as(s, setup, i, dt, !near);
        if other.converged {
            return other;
        }
    }
    first
}

/// [`solve`], and where it fails with the charge edges and the outlets live, the same solve with
/// both set aside: the arithmetic from before Phase 13, which books nothing past full. Reported
/// unconverged even where that one converges, since it is an answer with no edge in it.
///
/// `docs/plans/plating-unconverged-runaway.md`'s rule, for the same reason. An unconverged field
/// is not a state, and what the edges and the outlets make of one ran off to NaN within a minute
/// of an electrolyte running dry (0 °C and −10 °C, 2C, a filmed cell), where the old rows stay
/// finite. `setup` is left as the solve handed back used it, for the caller to book and commit by.
fn solve_or_set_aside(s: &DfnState, setup: &mut StepSetup<'_>, i: f64, dt: f64) -> Solved {
    let solved = solve(s, setup, i, dt);
    if solved.converged || !i.is_finite() || !(setup.edges && reaches_edges(s, setup, i)) {
        return solved;
    }
    setup.edges = false;
    let mut without = solve(s, setup, i, dt);
    without.converged = false;
    without
}

/// How near a charge edge, as a fraction of `c_max` from full or empty, a surface has to be for
/// the potential form of the reaction rows ([`solve`]): ten times the edge's own width.
const NEAR_EDGE: f64 = 10.0 * SURFACE_EDGE;

/// Whether any particle surface the unknowns `u` imply is within [`NEAR_EDGE`] of its charge
/// edge: a negative one full or a positive one empty.
fn at_an_edge(setup: &StepSetup<'_>, u: &[f64]) -> bool {
    let (n_c, p_c) = (
        setup.sides.neg.p.c_max_mol_per_m3,
        setup.sides.pos.p.c_max_mol_per_m3,
    );
    let first_pos = setup.grid.first_pos();
    let surface = |part: &Particle, nd: usize| part.c0 + part.beta * u[NVAR * nd + JJ];
    let mut neg = setup.parts_neg.iter().enumerate();
    let mut pos = setup.parts_pos.iter().enumerate();
    neg.any(|(k, p)| surface(p, k) > (1.0 - NEAR_EDGE) * n_c)
        || pos.any(|(k, p)| surface(p, first_pos + k) < NEAR_EDGE * p_c)
}

/// Whether a step at `i` can put a node at its charge edge or run an outlet: a charge or a rest,
/// or a cell that starts at an edge, holding metal, or oxidising. A discharge from inside the
/// window cannot, and one driven past empty can fail with its iterates anywhere, where these
/// branches would only move the wreckage (`docs/plans/phase-13-slice-c-dfn.md`).
fn reaches_edges(s: &DfnState, setup: &StepSetup<'_>, i: f64) -> bool {
    let onset = setup.sides.overcharge.oxidation_onset_v;
    let nodes = s.u.chunks_exact(NVAR).skip(setup.grid.first_pos());
    i <= 0.0
        || s.metal_mol_m2.iter().any(|&q| q > 0.0)
        || starts_at_an_edge(s, setup)
        || nodes.into_iter().any(|n| n[PHIS] - n[PHIE] > onset)
}

/// Whether the step starts with a node at its charge edge: [`at_an_edge`] at the last step's
/// reaction currents, which the state carries.
fn starts_at_an_edge(s: &DfnState, setup: &StepSetup<'_>) -> bool {
    s.u.len() == NVAR * setup.grid.n() && at_an_edge(setup, &s.u)
}

/// A starting guess that owes the last step's current nothing: no reaction anywhere, each
/// electrode node at the potential of its zero-current surface, the electrolyte as stored and
/// at one potential.
fn rest_guess(s: &DfnState, setup: &StepSetup<'_>) -> Vec<f64> {
    let (grid, sides) = (setup.grid, setup.sides);
    let mut u = vec![0.0; NVAR * grid.n()];
    for (k, &c) in s.c_e.iter().enumerate() {
        u[NVAR * k + CE] = c;
    }
    let mut seed = |side: &Side<'_>, parts: &[Particle], first: usize| {
        for (k, p) in parts.iter().enumerate() {
            let x = p.c0 / side.p.c_max_mol_per_m3;
            u[NVAR * (first + k) + PHIS] = ocp_at(side.p, x, sides.temp_k, sides.t_ref_k);
        }
    };
    seed(&sides.neg, &setup.parts_neg, 0);
    seed(&sides.pos, &setup.parts_pos, grid.first_pos());
    u
}

/// [`solve`] with its reaction rows in one form throughout, both retries included.
fn solve_as(s: &DfnState, setup: &StepSetup<'_>, i: f64, dt: f64, potential_rows: bool) -> Solved {
    let solve_from = |s: &DfnState, setup: &StepSetup<'_>, i: f64, dt: f64, g: Option<&[f64]>| {
        solve_from(s, setup, i, dt, g, potential_rows)
    };
    let first = solve_from(s, setup, i, dt, None);
    if first.converged || !i.is_finite() {
        return first;
    }
    // In current. At `i = 0` there is nothing to ramp.
    if i != 0.0 {
        const STAGES: u32 = 4;
        let mut guess: Option<Vec<f64>> = None;
        for m in 1..STAGES {
            let r = solve_from(
                s,
                setup,
                i * f64::from(m) / f64::from(STAGES),
                dt,
                guess.as_deref(),
            );
            if !r.converged {
                guess = None;
                break;
            }
            guess = Some(r.u);
        }
        if let Some(g) = guess {
            let r = solve_from(s, setup, i, dt, Some(&g));
            if r.converged {
                return r;
            }
        }
    }
    // In step length: each rung's particle maps are built for its own length, from the
    // same start-of-step profiles `setup` was.
    let sides = setup.sides;
    for halvings in [3_i32, 6] {
        let mut guess: Option<Vec<f64>> = None;
        let mut reached = true;
        for h in (1..=halvings).rev() {
            let dt_h = dt * 0.5_f64.powi(h);
            let (parts_neg, parts_pos) = particles(s, sides, dt_h);
            let rung = StepSetup {
                sides,
                grid: setup.grid,
                dfn: setup.dfn,
                parts_neg,
                parts_pos,
                c_e0: setup.c_e0,
                edges: setup.edges,
            };
            let r = solve_from(s, &rung, i, dt_h, guess.as_deref());
            if !r.converged {
                reached = false;
                break;
            }
            guess = Some(r.u);
        }
        if reached {
            let r = solve_from(s, setup, i, dt, guess.as_deref());
            if r.converged {
                return r;
            }
        }
    }
    first
}

/// One damped Newton solve of the step, started from `guess` where one is given (a
/// retry's; see [`solve`]) and from the last step's converged vector otherwise.
fn solve_from(
    s: &DfnState,
    setup: &StepSetup<'_>,
    i: f64,
    dt: f64,
    guess: Option<&[f64]>,
    potential_rows: bool,
) -> Solved {
    let grid = setup.grid;
    let sides = setup.sides;
    let n = grid.n();
    let m = NVAR * n;
    let i_app = i / sides.area_m2;
    let mut sys = system(s, setup, i, dt);
    sys.potential_rows = potential_rows;

    // Start from the previous step's converged vector, but re-seed the concentration slots
    // from the stored field: they are the same quantity, and a step that ended badly must
    // not be able to poison the guess with a `c_e` the state does not hold.
    let mut u = if s.u.len() == m {
        s.u.clone()
    } else {
        vec![0.0; m]
    };
    for (idx, &c) in s.c_e.iter().enumerate() {
        u[NVAR * idx + CE] = c;
    }
    if let Some(g) = guess.filter(|g| g.len() == m) {
        u.copy_from_slice(g);
    }

    let scale = row_scale(grid, setup.c_e0, i_app, dt);
    let norm = |r: &[f64]| {
        r.iter()
            .zip(&scale)
            .map(|(a, sc)| (a / sc).abs())
            .fold(
                0.0_f64,
                |acc, v| if v > acc || v.is_nan() { v } else { acc },
            )
    };

    let mut tr: Vec<Transport> = Vec::with_capacity(n);
    let mut r = vec![0.0; m];
    let mut rp = vec![0.0; m];
    let mut du = vec![0.0; m];
    let mut trial = vec![0.0; m];
    let mut band = Band::new(m);
    let mut converged = false;

    // The residual and its norm are carried across the loop boundary rather than
    // recomputed at the top of each pass: the damping search below has already evaluated
    // both at the point it accepted, and re-deriving them would double this solve's
    // residual evaluations — which are the dominant cost once the Jacobian is analytic.
    sys.transports(&u, &mut tr);
    sys.residual(&u, &tr, &mut r);
    let mut resid = norm(&r);

    for _ in 0..NEWTON_ITER_CAP {
        if resid < NEWTON_TOL {
            converged = true;
            break;
        }
        if !resid.is_finite() {
            break;
        }
        sys.jacobian(&u, &tr, &mut band);
        if !band.factor() {
            break;
        }
        for (d, v) in du.iter_mut().zip(r.iter()) {
            *d = -*v;
        }
        band.solve(&mut du);
        // Damping: accept the full Newton step only if it reduces the scaled residual, and
        // halve until it does. The electrolyte's `sinh` kinetics make a full step overshoot
        // badly at high rate, which is where the spike's unconverged steps came from
        // before this was added.
        //
        // The halving happens at the *top* of each attempt rather than the bottom, which
        // is what keeps `trial`, `tr`, `rp` and `nr` describing the same point when the
        // search gives up: a search that halved on the way out would leave the carried
        // residual belonging to a step twice the size of the one taken, and every
        // subsequent convergence verdict would be about a point the solve is not at.
        let mut lambda = 1.0;
        let mut nr = f64::INFINITY;
        for attempt in 0..DAMPING_ATTEMPTS {
            if attempt > 0 {
                lambda *= 0.5;
            }
            for k in 0..m {
                trial[k] = u[k] + lambda * du[k];
            }
            sys.transports(&trial, &mut tr);
            sys.residual(&trial, &tr, &mut rp);
            nr = norm(&rp);
            if nr.is_finite() && nr < resid {
                break;
            }
        }
        // Whether or not the search succeeded, the smallest step it tried is taken: the
        // next iteration's residual is what decides whether that was recoverable.
        u.copy_from_slice(&trial);
        r.copy_from_slice(&rp);
        resid = nr;
    }

    // --- the tangent, off the Jacobian at the *converged* point.
    //
    // `∂R/∂i_app` is nonzero only where the applied current enters, which is the solid
    // charge row at each current collector: `−1` at the negative one (where it is the
    // inbound face) and `+1` at the positive. So `du/di_app = −J⁻¹·∂R/∂i_app` is one
    // back-substitution against a factorisation this solve has already paid for, and
    // `dV/di` reads straight off it — exact to the discretisation rather than a difference
    // quotient, and a small fraction of one residual evaluation.
    //
    // The Jacobian is re-assembled here rather than reusing the last iteration's, which
    // was taken one Newton step short of the answer. That costs one assembly and one
    // factorisation, and buys a tangent that is actually tangent to the curve at the point
    // reported.
    // In the rows' own form whichever the solve used: [`sub_step_sensitivity`] writes its
    // right-hand side against that one, and at the root the two give the same tangent.
    sys.potential_rows = false;
    sys.transports(&u, &mut tr);
    sys.jacobian(&u, &tr, &mut band);
    let mut dv_di = 0.0;
    let factored = band.factor();
    if factored {
        let mut rhs = vec![0.0; m];
        rhs[PHIS] = 1.0;
        rhs[NVAR * (n - 1) + PHIS] = -1.0;
        band.solve(&mut rhs);
        // V = φ_s(last) − φ_s(0), and `i_app = i/area`.
        dv_di = (rhs[NVAR * (n - 1) + PHIS] - rhs[PHIS]) / sides.area_m2;
    }
    let v_solid = u[NVAR * (n - 1) + PHIS] - u[PHIS];
    let r_tangent = floor_r(-dv_di + sides.r_contact);
    Solved {
        u,
        v_terminal: v_solid - i * sides.r_contact,
        r_tangent,
        converged,
        jac: factored.then_some(band),
    }
}

/// The system one solve of the step at current `i` \[A\] over `dt` seconds is made of.
fn system<'a>(s: &'a DfnState, setup: &'a StepSetup<'a>, i: f64, dt: f64) -> System<'a> {
    let sides = setup.sides;
    System {
        grid: setup.grid,
        dfn: setup.dfn,
        sides,
        parts_neg: &setup.parts_neg,
        parts_pos: &setup.parts_pos,
        c_e_old: &s.c_e,
        dt,
        i_app: i / sides.area_m2,
        kd_coef: kd_coef(setup.dfn, sides.temp_k),
        film: Film::of(s, sides),
        electrolyte: electrolyte_ratio(setup.dfn, sides.temp_k),
        plating: Plating::of(s, setup.dfn),
        edges: setup.edges && reaches_edges(s, setup, i),
        potential_rows: false,
        metal: &s.metal_mol_m2,
    }
}

/// Write one converged solve into the cell: the electrolyte straight off the solved field,
/// the particles reconstructed by the same linearity the affine map was built on, and the
/// unknowns as the next solve's starting guess.
fn commit(s: &mut DfnState, setup: &StepSetup<'_>, solved: &Solved) {
    let first_pos = setup.grid.first_pos();
    for (idx, c) in s.c_e.iter_mut().enumerate() {
        *c = solved.u[NVAR * idx + CE];
    }
    for (idx, prof) in s.c_neg.iter_mut().enumerate() {
        let j = solved.u[NVAR * idx + JJ];
        let p = &setup.parts_neg[idx];
        for (k, v) in prof.iter_mut().enumerate() {
            *v = p.prof0[k] + j * (p.prof1[k] - p.prof0[k]);
        }
    }
    for (idx, prof) in s.c_pos.iter_mut().enumerate() {
        let j = solved.u[NVAR * (first_pos + idx) + JJ];
        let p = &setup.parts_pos[idx];
        for (k, v) in prof.iter_mut().enumerate() {
            *v = p.prof0[k] + j * (p.prof1[k] - p.prof0[k]);
        }
    }
    s.u.clone_from(&solved.u);
}

/// What the outlets past full carried at one converged field \[A, discharge-positive\]:
/// `(deposition, oxidation)`, and with it the metal each negative node ends the step on. Booked
/// into `s` before [`commit`] moves the particles, off the very function the charge rows
/// carried ([`System::outlet`]), so the lithium the solve moved and the lithium booked are one
/// number. The deposition is a threshold cell's; the plating reaction's is [`march`]'s to book.
fn book_outlets(s: &mut DfnState, setup: &StepSetup<'_>, u: &[f64], i: f64, dt: f64) -> (f64, f64) {
    let (grid, sides) = (setup.grid, setup.sides);
    let mut dep = 0.0;
    let mut ox = 0.0;
    let mut metal: Option<Vec<f64>> = None;
    {
        let sys = system(s, setup, i, dt);
        if !sys.edges {
            return (0.0, 0.0);
        }
        let w = |k: usize| u[NVAR * k + PHIS] - u[NVAR * k + PHIE];
        if s.plating.is_none() {
            for k in 0..grid.n_n {
                let q = s.metal_mol_m2.get(k).copied().unwrap_or(0.0);
                if q <= 0.0 && w(k) >= sides.full.u {
                    continue;
                }
                let t = sys.transport(u[NVAR * k + CE], k);
                if let Some((p, _)) = sys.outlet(u, &t, k) {
                    dep += p.j * sides.neg.a_s * sides.area_m2 * grid.h[k];
                    let m = metal.get_or_insert_with(|| s.metal_mol_m2.clone());
                    if let Some(m) = m.get_mut(k) {
                        *m = (q - p.j * dt / FARADAY_C_PER_MOL).max(0.0);
                    }
                }
            }
        }
        for k in grid.first_pos()..grid.n() {
            if w(k) <= sides.overcharge.oxidation_onset_v {
                continue;
            }
            let t = sys.transport(u[NVAR * k + CE], k);
            if let Some((p, _)) = sys.outlet(u, &t, k) {
                ox -= p.j * sides.pos.a_s * sides.area_m2 * grid.h[k];
            }
        }
    }
    if let Some(m) = metal {
        s.metal_mol_m2 = m;
    }
    if ox != 0.0 {
        s.oxidised_mol -= ox * dt / FARADAY_C_PER_MOL;
    }
    (dep, ox)
}

/// What a plating cell's step produced, beyond the end-of-step solve.
struct Marched {
    /// The electrolyte's oxidation \[A, `<= 0`\] at the end of the step and its mean over it.
    i_ox: (f64, f64),
    /// The last sub-step's solve, its tangent replaced by the whole step's
    /// (`dV_end/di` through every sub-step), and `converged` only if every sub-step was.
    solved: Solved,
    /// Whether every sub-step's particle surfaces stayed inside `[0, c_max]`.
    in_range: bool,
    /// The plating reaction's share of the heat \[W\] at the end of the step: `I_pl·U_n`,
    /// `I_pl` the cell's plating current (discharge-positive) and `U_n` the negative's bulk
    /// stored-energy potential. See [`advance`].
    heat_end_w: f64,
    /// The same over the step, its sub-steps' end instants averaged.
    heat_mean_w: f64,
    /// Whether any node plated lithium on any sub-step: what raises
    /// [`EventFlags::PLATING_RISK`] on a cell running the reaction.
    plated: bool,
}

/// The cell's current \[A, discharge-positive\] in the plating reaction, from the per-node
/// current densities `rates`, and the negative's bulk stored-energy potential \[V\].
fn plating_current_a(rates: &[PlatingRate], sides: &Sides<'_>, grid: &Grid) -> f64 {
    let per_node = sides.neg.a_s * sides.area_m2;
    rates
        .iter()
        .enumerate()
        .map(|(k, r)| r.j * per_node * grid.h[k])
        .sum()
}

/// March a plating cell `s` through one step of `dt` seconds at the solid's current `i_p`
/// \[A\] in [`plating_substeps`] sub-steps, committing each and booking its plating into
/// [`DfnState::plating`]. `s` is the cell [`advance`] commits, or a probe's throwaway copy.
///
/// # The booking is the solve's
/// Each sub-step's plating is read off its converged field through [`System::plating`] —
/// the very function its charge rows carried — so the lithium the solve moved and the
/// lithium booked are one number, and the ledger closes to rounding. A share `dead_share` of
/// what plates goes to the dead store at once; stripping takes from the reversible store,
/// which the solve's cap already bounded.
///
/// # The tangent is the whole step's
/// Over one solve the tangent comes off its Jacobian as a sensitivity (see [`solve_from`]).
/// Over several, each sub-step starts where the last ended, and that start moves with the
/// current too: the electrolyte, the particles' profiles and the reversible store. They are
/// carried as sensitivities `∂/∂i` alongside — every one of the maps between sub-steps is
/// linear (the particles' backward-Euler diffusion, the commit) or differentiated here (the
/// booking) — and each sub-step's factorised Jacobian takes them in one more
/// back-substitution. A difference quotient of a chain of Newton solves would read their
/// tolerance as slope.
///
/// # A sub-step the reaction cannot be solved on is solved without it
/// Where the solve with the reaction fails, that sub-step is solved again with
/// [`DfnState::plating`] set aside, and that solve is the one committed: nothing plated,
/// nothing booked, every rate zero. An unconverged field is not a state, and booking the
/// plating it implies ran away — after a cold 2C charge on the fine grid the rest's failed
/// Newtons put one node near the current collector, its electrolyte at the floor, at a rate
/// growing tenfold a step to infinity and NaN within a minute, where a threshold cell on the
/// same unconverged rest stays finite. Booking nothing was not enough: the reaction's term
/// inside the solve still dragged the particles off. The sub-step still reports itself
/// unconverged. See `docs/plans/plating-unconverged-runaway.md`.
fn march(
    s: &mut DfnState,
    spm: &SpmParams,
    dfn: &DfnParams,
    sides: &Sides<'_>,
    grid: &Grid,
    i_p: f64,
    dt: f64,
) -> Marched {
    let n_sub = plating_substeps(dt);
    let h = dt / n_sub as f64;
    let n = grid.n();
    let n_n = grid.n_n;
    let dead_share = dfn.plating.as_ref().map_or(0.0, |pl| pl.dead_share);
    let t_plus = dfn.transference_number;
    // Sensitivities `∂/∂i` of the sub-step's start: electrolyte per node, each electrode
    // node's shell profile, and the reversible store per negative node. All zero at the
    // step's start, which does not move with the current.
    let sens = n_sub > 1;
    let mut d = Sensitivity {
        ce: vec![0.0; if sens { n } else { 0 }],
        neg: if sens {
            s.c_neg.iter().map(|c| vec![0.0; c.len()]).collect()
        } else {
            Vec::new()
        },
        pos: if sens {
            s.c_pos.iter().map(|c| vec![0.0; c.len()]).collect()
        } else {
            Vec::new()
        },
        q: vec![0.0; if sens { n_n } else { 0 }],
    };
    let mut tr: Vec<Transport> = Vec::with_capacity(n);
    let mut rates = vec![PlatingRate::default(); n_n];
    let mut in_range = true;
    let mut converged = true;
    let mut heat_sum = 0.0;
    let mut heat_end = 0.0;
    let mut last: Option<Solved> = None;
    let mut dv_di = 0.0;
    let mut any_plated = false;
    let (mut i_ox_end, mut i_ox_sum) = (0.0, 0.0);
    for _ in 0..n_sub {
        let mut setup = setup_for(s, spm, dfn, sides, grid, h);
        let mut solved = solve(s, &setup, i_p, h);
        converged &= solved.converged;
        // A failed reaction solve is solved again without the reaction (above). The stores
        // are set aside until the rates and the tangent below have been read off that solve,
        // so both see no reaction either; the booking after puts them back untouched.
        let set_aside = if solved.converged {
            None
        } else {
            s.plating.take()
        };
        if set_aside.is_some() {
            // Past full too: neither an edge nor an outlet, by [`solve_or_set_aside`]'s rule.
            setup.edges = false;
            solved = solve(s, &setup, i_p, h);
        }
        in_range &= surfaces_in_range(&setup, &solved.u);
        // The plating each node's charge rows carried, at the converged field.
        {
            let sys = system(s, &setup, i_p, h);
            sys.transports(&solved.u, &mut tr);
            for (k, rate) in rates.iter_mut().enumerate() {
                *rate = sys
                    .plating(&solved.u, &tr[k], k)
                    .map_or_else(PlatingRate::default, |(r, _)| r);
            }
            if sens {
                dv_di = sub_step_sensitivity(&sys, &setup, &solved, &tr, &rates, t_plus, h, &mut d);
            }
        }
        if set_aside.is_some() {
            s.plating = set_aside;
        }
        // Book the sub-step's plating, before the commit moves the particles.
        if let Some(pl) = s.plating.as_mut() {
            let nodes = n_n
                .min(pl.reversible_mol_m2.len())
                .min(pl.dead_mol_m2.len());
            let stores = pl
                .reversible_mol_m2
                .iter_mut()
                .zip(pl.dead_mol_m2.iter_mut());
            for (rate, (rev, dead)) in rates.iter().zip(stores).take(nodes) {
                let plated = -rate.j * h / FARADAY_C_PER_MOL;
                if plated > 0.0 {
                    any_plated = true;
                    *dead += dead_share * plated;
                    *rev += (1.0 - dead_share) * plated;
                } else {
                    *rev = (*rev + plated).max(0.0);
                }
            }
        }
        i_ox_end = book_outlets(s, &setup, &solved.u, i_p, h).1;
        i_ox_sum += i_ox_end;
        commit(s, &setup, &solved);
        let i_pl = plating_current_a(&rates, sides, grid);
        let x = bulk_stoich(&s.c_neg, spm.negative.c_max_mol_per_m3);
        heat_end = i_pl * energy_potential(&spm.negative, x, spm.t_ref_k);
        heat_sum += heat_end;
        last = Some(solved);
    }
    let mut solved = last.expect("plating_substeps is at least 1");
    solved.converged = converged;
    if sens {
        solved.r_tangent = floor_r(-dv_di + sides.r_contact);
    }
    Marched {
        i_ox: (i_ox_end, i_ox_sum / n_sub as f64),
        solved,
        in_range,
        heat_end_w: heat_end,
        heat_mean_w: heat_sum / n_sub as f64,
        plated: any_plated,
    }
}

/// What a sub-step's start owes the current: `∂/∂i` \[per A\] of each quantity one sub-step
/// hands the next — the electrolyte per node, each electrode node's shell profile, and the
/// reversible store per negative node. See [`march`].
struct Sensitivity {
    ce: Vec<f64>,
    neg: Vec<Vec<f64>>,
    pos: Vec<Vec<f64>>,
    q: Vec<f64>,
}

/// One sub-step of [`march`]'s tangent: `du/di` at its converged field, from the sensitivities
/// of its start, which it then advances to its end. Returns `∂(φ_s(last) − φ_s(0))/∂i` at the
/// end of this sub-step \[ohms, negated\].
///
/// The sub-step's residual `R(u; i, c_e,old, c0, q) = 0` moves with `i` directly, where the
/// applied current enters the two collectors' solid rows, and through its start: the mass rows'
/// `−ε·h·c_e,old/dt`, each Butler–Volmer row through its particle's zero-current surface `c0`
/// (linear in the shell profile it starts from), and, where the stripping cap binds, the plating
/// rate `F·q/h`. So `du/di = −J⁻¹·(∂R/∂i + ∂R/∂start · d start/di)`, one back-substitution.
#[allow(clippy::too_many_arguments)]
fn sub_step_sensitivity(
    sys: &System<'_>,
    setup: &StepSetup<'_>,
    solved: &Solved,
    tr: &[Transport],
    rates: &[PlatingRate],
    t_plus: f64,
    h: f64,
    d: &mut Sensitivity,
) -> f64 {
    let Sensitivity {
        ce: d_ce,
        neg: d_neg,
        pos: d_pos,
        q: d_q,
    } = d;
    let g = setup.grid;
    let sides = setup.sides;
    let n = g.n();
    let first_pos = g.first_pos();
    let Some(jac) = solved.jac.as_ref() else {
        return 0.0;
    };
    let u = &solved.u;
    let mut rhs = vec![0.0; NVAR * n];
    // −∂R/∂i at the collectors.
    rhs[PHIS] += 1.0 / sides.area_m2;
    rhs[NVAR * (n - 1) + PHIS] -= 1.0 / sides.area_m2;
    // −∂R/∂c_e,old · d c_e,old.
    for i in 0..n {
        rhs[NVAR * i + CE] += g.eps_e[i] * g.h[i] / h * d_ce[i];
    }
    // The particles' start: each node's zero-current surface moves with its profile, and the
    // map from profile to surface is linear (one diffusion at zero flux, then the surface).
    // The shifted profile is kept: it is also the profile's own start-of-advance.
    let zero_flux = |prof: &mut Vec<f64>, side: &Side<'_>| {
        diffuse(prof, side.p.particle_radius_m, side.d_s, 0.0, h);
        c_surface(prof, side.p.particle_radius_m, side.d_s, 0.0)
    };
    for i in 0..n {
        let (prof, side) = match g.region(i) {
            Region::Neg => (&mut d_neg[i], &sides.neg),
            Region::Pos => (&mut d_pos[i - first_pos], &sides.pos),
            Region::Sep => continue,
        };
        let dc0 = zero_flux(prof, side);
        if let Some((j_e, ..)) = sys.held(u, &tr[i], i) {
            // r_j = j − j_e, j_e = (c_edge − c0)/β, or a constant zero.
            if let Some(part) = sys.particle(i).filter(|_| j_e != 0.0) {
                rhs[NVAR * i + JJ] -= dc0 / part.beta;
            }
            continue;
        }
        let k = sys.kinetics(u, &tr[i], i);
        let sh = math::sinh(k.arg);
        let ch = math::cosh(k.arg);
        // r_j = j − 2·i0(c_s)·sinh(scale·(… − U(c_s))), c_s = c0 + β·j.
        let dr_dcs = -2.0 * (k.di0_dcs * sh - k.i0 * ch * k.scale * k.docp_dcs) * k.cs_live;
        rhs[NVAR * i + JJ] -= dr_dcs * dc0;
    }
    // Where the stripping cap binds, the plating rate is the store's.
    for (k, (r, &dq)) in rates.iter().zip(d_q.iter()).enumerate() {
        if r.dj_dq == 0.0 || dq == 0.0 {
            continue;
        }
        let dj = r.dj_dq * dq;
        let w_ce = -g.a_s[k] * (1.0 - t_plus) / FARADAY_C_PER_MOL * g.h[k];
        let w_pe = -g.a_s[k] * g.h[k];
        let w_ps = g.a_s[k] * g.h[k];
        rhs[NVAR * k + CE] -= w_ce * dj;
        if k > 0 {
            rhs[NVAR * k + PHIE] -= w_pe * dj;
        }
        rhs[NVAR * k + PHIS] -= w_ps * dj;
    }
    jac.solve(&mut rhs);
    let du = rhs;
    // Advance the start's sensitivities to this sub-step's end.
    for (i, d) in d_ce.iter_mut().enumerate() {
        *d = du[NVAR * i + CE];
    }
    for (i, prof) in d_neg.iter_mut().enumerate() {
        let p = &setup.parts_neg[i];
        let dj = du[NVAR * i + JJ];
        for (k, v) in prof.iter_mut().enumerate() {
            *v += dj * (p.prof1[k] - p.prof0[k]);
        }
    }
    for (i, prof) in d_pos.iter_mut().enumerate() {
        let p = &setup.parts_pos[i];
        let dj = du[NVAR * (first_pos + i) + JJ];
        for (k, v) in prof.iter_mut().enumerate() {
            *v += dj * (p.prof1[k] - p.prof0[k]);
        }
    }
    // The store, through the booking rule.
    let dead_share = sys.plating.map_or(0.0, |pl| pl.params.dead_share);
    for (k, dq) in d_q.iter_mut().enumerate() {
        let r = rates[k];
        let deta_dj = -sys.film.map_or(0.0, |f| f.r_area(k));
        let dj = r.dj_deta
            * (du[NVAR * k + PHIS] - du[NVAR * k + PHIE] + deta_dj * du[NVAR * k + JJ])
            + r.dj_dce * du[NVAR * k + CE]
            + r.dj_dq * *dq;
        let plated = -r.j * h / FARADAY_C_PER_MOL;
        let d_plated = -dj * h / FARADAY_C_PER_MOL;
        let q = sys
            .plating
            .and_then(|pl| pl.reversible_mol_m2.get(k).copied())
            .unwrap_or(0.0);
        *dq = if plated > 0.0 {
            *dq + (1.0 - dead_share) * d_plated
        } else if q + plated > 0.0 {
            *dq + d_plated
        } else {
            0.0
        };
    }
    // V = φ_s(last) − φ_s(0) − i·r_contact; the contact term is the caller's.
    du[NVAR * (n - 1) + PHIS] - du[PHIS]
}

/// `V` is strictly decreasing in `i` on any state this model can reach, so `r > 0`. The
/// floor is not physics: the pack solve divides by `r`, and this is the guarantee it needs
/// held up on a state driven somewhere pathological, so that `step` reports a bad number
/// rather than panicking or committing NaN. Same constant and same argument as
/// `spm::probe_at`. Applied to **every** slope this model hands the pack — the solve's own
/// and the continuation's past the edge ([`past_edge`]), whose difference quotient rounded
/// to exactly zero at 1.2e10 A (`docs/plans/dfn-split-nan.md`).
const R_FLOOR_OHMS: f64 = 1.0e-9;

fn floor_r(r: f64) -> f64 {
    if r.is_finite() && r > R_FLOOR_OHMS {
        r
    } else {
        R_FLOOR_OHMS
    }
}

/// Mean stoichiometry of one electrode's particles across x, each particle's own profile
/// already volume-averaged over r by [`mean_concentration`].
///
/// # A plain mean is the exact volume weighting here, and only here
/// [`Grid::of`] gives every node in a region the same width, so weighting by node width
/// would multiply and divide by one constant. This takes the mean directly rather than
/// carrying a weight vector that is always uniform: a signature that promises weighting
/// its callers do not supply reads as working, and it would allocate a throwaway `Vec` on
/// a path the pack walks twice per cell per step. **A future non-uniform grid has to change
/// this function**, which is the trade, and is why the constraint is written down here
/// rather than left in `Grid`.
fn bulk_stoich(profiles: &[Vec<f64>], c_max: f64) -> f64 {
    if profiles.is_empty() {
        return 0.0;
    }
    let sum: f64 = profiles.iter().map(|p| mean_concentration(p)).sum();
    sum / profiles.len() as f64 / c_max
}

/// Ground-truth state of charge, in \[0, 1\]: the negative electrode's mean stoichiometry
/// mapped onto its usable window.
///
/// A readout rather than a counter, exactly as [`crate::spm::soc`] is — read that doc for
/// what that costs and why it is still the right meaning. The only difference here is that
/// the mean runs over x as well as r, because a DFN has a lithium distribution through the
/// electrode and not just through a particle.
///
/// # Lithium sitting as metal
/// On a cell running the plating reaction, the **reversible** plated lithium counts as stored
/// charge, as if it were in the graphite (`δx_rev`, [`plated_shift`]): it never entered a
/// particle, but it strips back into one on a rest and delivers its charge on a discharge, so
/// leaving it out would make the reading rise at zero current and break `∫I·dt = ΔSOC·Q`.
/// The **dead** lithium is gone, and shortens the window at the top instead
/// ([`lithium_loss_shift`]). See `docs/plans/phase-12-slice-c-health.md`.
#[must_use]
pub(crate) fn soc(s: &DfnState, spm: &SpmParams) -> f64 {
    raw_soc(s, spm).clamp(0.0, 1.0)
}

/// [`soc`] before the clamp — the value that says whether a limit was passed.
#[must_use]
fn raw_soc(s: &DfnState, spm: &SpmParams) -> f64 {
    let e = &spm.negative;
    let x = bulk_stoich(&s.c_neg, e.c_max_mol_per_m3);
    match plated_shift(s, spm) {
        Some((rev, _)) => cell_window_fraction_neg(s, spm, x + rev),
        None if s.metal_mol_m2.iter().any(|&q| q > 0.0) => {
            cell_window_fraction_neg(s, spm, x + metal_stoich(&s.metal_mol_m2, spm))
        }
        None => cell_window_fraction_neg(s, spm, x),
    }
}

/// Metal held per negative node, `q` \[mol/m²\], as the stoichiometry it would be in the
/// graphite; see [`plated_shift`] for the conversion.
#[must_use]
fn metal_stoich(q: &[f64], spm: &SpmParams) -> f64 {
    let e = &spm.negative;
    if q.is_empty() {
        0.0
    } else {
        3.0 * (q.iter().sum::<f64>() / q.len() as f64) / (e.particle_radius_m * e.c_max_mol_per_m3)
    }
}

/// The reversible and dead plated lithium on this cell's negative, each as the
/// stoichiometry it would be in the graphite, `(δx_rev, δx_dead)`, or `None` on a cell that
/// runs no plating reaction.
///
/// A node's store is per m² of particle interface, and a particle's interface per its volume
/// is `3/R_p`, so `q` mol/m² is `3·q/(R_p·c_max)` of stoichiometry; the electrode's is the
/// mean over its nodes, which are equal in width ([`bulk_stoich`]'s reason).
#[must_use]
fn plated_shift(s: &DfnState, spm: &SpmParams) -> Option<(f64, f64)> {
    let pl = s.plating.as_ref()?;
    Some((
        metal_stoich(&pl.reversible_mol_m2, spm),
        metal_stoich(&pl.dead_mol_m2, spm),
    ))
}

/// The dead plated lithium as a share of the fresh electrodes' window, `δx_dead/Δx`, or `None`
/// on a cell that runs no plating reaction: the capacity plating has cost, which the pack adds
/// to the loss its resistance grows with (`docs/plans/phase-12-slice-c-health.md`).
#[must_use]
pub(crate) fn dead_capacity_fraction(s: &DfnState, spm: &SpmParams) -> Option<f64> {
    let e = &spm.negative;
    plated_shift(s, spm).map(|(_, dead)| dead / (e.stoich_max - e.stoich_min))
}

/// The mean over the negative's nodes of the film's growth past its fresh thickness \[m\],
/// `mean(L_i − L0)`, or `None` on a cell with no film.
///
/// A plain mean is the volume weighting for the reason [`bulk_stoich`]'s is: every node in
/// the negative has the same width. The film's lithium count and [`soc`] both read the
/// electrode through that one reduction, which is what keeps them on one scale.
#[must_use]
fn film_growth_mean_m(s: &DfnState, spm: &SpmParams) -> Option<f64> {
    let (l, sei) = (s.film_thickness_m.as_deref()?, spm.sei.as_ref()?);
    if l.is_empty() {
        return Some(0.0);
    }
    let sum: f64 = l.iter().map(|x| x - sei.initial_thickness_m).sum();
    Some(sum / l.len() as f64)
}

/// The film's mean thickness across the negative \[m\], or `None` on a cell with no film:
/// what [`crate::FilmView::thickness_m`] reports for a `Dfn` cell.
#[must_use]
pub(crate) fn film_thickness_mean_m(s: &DfnState) -> Option<f64> {
    let l = s.film_thickness_m.as_deref()?;
    if l.is_empty() {
        return Some(0.0);
    }
    Some(l.iter().sum::<f64>() / l.len() as f64)
}

/// How far the film has moved the negative's **full** down, as a stoichiometry — the
/// `Spm`'s [`crate::spm::film_shift`] on the mean growth across the nodes, since each node's
/// particles lose `3·Z·δL/(V̄·R_p)` in concentration and the electrode's stoichiometry is
/// their mean. `None` on a cell with no film.
#[must_use]
fn film_shift(s: &DfnState, spm: &SpmParams) -> Option<f64> {
    let dl = film_growth_mean_m(s, spm)?;
    let (sei, e) = (spm.sei.as_ref()?, &spm.negative);
    Some(
        3.0 * sei.li_per_sei * dl
            / (sei.partial_molar_volume_m3_per_mol * e.c_max_mol_per_m3 * e.particle_radius_m),
    )
}

/// How far the lithium this cell has lost has moved the negative's **full** down, as a
/// stoichiometry: the film's [`film_shift`] plus the dead plated lithium's ([`plated_shift`]).
/// Both are lithium gone from the cyclable inventory, so both shorten the window at the top
/// by the same conversion. `None` on a cell with neither; a cell with one carries exactly
/// that one's shift, no `+ 0.0` taken, so a film-only cell reads as it did.
#[must_use]
fn lithium_loss_shift(s: &DfnState, spm: &SpmParams) -> Option<f64> {
    match (film_shift(s, spm), plated_shift(s, spm)) {
        (Some(film), Some((_, dead))) => Some(film + dead),
        (Some(film), None) => Some(film),
        (None, Some((_, dead))) => Some(dead),
        (None, None) => None,
    }
}

/// Where a negative stoichiometry sits on the usable window this cell has today; exactly
/// [`window_fraction_neg`] on a cell that has lost no lithium to a film or to plating. The
/// `Spm`'s twin, for the same reason.
#[must_use]
fn cell_window_fraction_neg(s: &DfnState, spm: &SpmParams, stoich: f64) -> f64 {
    let e = &spm.negative;
    match lithium_loss_shift(s, spm) {
        Some(dx) => (stoich - e.stoich_min) / (e.stoich_max - dx - e.stoich_min),
        None => window_fraction_neg(stoich, e),
    }
}

/// The share of the fresh cell's capacity this cell's electrodes still hold, `1 − δx/Δx`,
/// `δx` the film's and the dead plated lithium's together, or `None` on a cell with neither.
/// See [`crate::spm::film_capacity_fraction`].
#[must_use]
pub(crate) fn electrode_capacity_fraction(s: &DfnState, spm: &SpmParams) -> Option<f64> {
    let e = &spm.negative;
    lithium_loss_shift(s, spm).map(|dx| 1.0 - dx / (e.stoich_max - e.stoich_min))
}

/// The lithium \[mol\] the film has taken from the negative since the cell was built,
/// `Z·mean(L_i − L0)·A_neg/V̄`, or `None` on a cell with no film.
#[must_use]
pub(crate) fn film_lithium_mol(s: &DfnState, spm: &SpmParams) -> Option<f64> {
    let dl = film_growth_mean_m(s, spm)?;
    let sei = spm.sei.as_ref()?;
    let area = Geometry::of(spm, &spm.negative).area_m2;
    Some(sei.li_per_sei * dl * area / sei.partial_molar_volume_m3_per_mol)
}

/// The resistance \[ohms\] the film's growth has added, as one number for the pack's
/// resistance ratio and [`crate::FilmView::resistance_ohm`], or `None` on a cell with no
/// film.
///
/// # The nodes' films in parallel, not in series
/// Each node's film sits in front of that node's share of the interface,
/// `A_neg/n` of it, as `ρ·(L_i − L0)` per unit area; the nodes carry the current side by
/// side, so the electrode's film resistance is their parallel combination,
/// `ρ·n / (A_neg·Σ 1/(L_i − L0))`. On an even film that is the `Spm`'s `ρ·(L − L0)/A_neg`
/// exactly. A node that has not grown (`L_i = L0`) shorts the rest, so the answer is `0.0`
/// there — which is a fresh cell's.
///
/// The film is **not** in series with the rest of the cell the way this number suggests:
/// it sits inside each node's reaction, so the reaction moves away from a thicker node, and
/// the pack's `mult·r/(r − r_film)` (see `Cell::soh_resistance_reported`) is exact only at
/// an even film. Under the uneven film a current makes, it is that ratio's approximation.
#[must_use]
pub(crate) fn film_resistance_ohm(s: &DfnState, spm: &SpmParams) -> Option<f64> {
    let (l, sei) = (s.film_thickness_m.as_deref()?, spm.sei.as_ref()?);
    let area = Geometry::of(spm, &spm.negative).area_m2;
    if l.is_empty() || l.iter().any(|x| *x <= sei.initial_thickness_m) {
        return Some(0.0);
    }
    let conductance: f64 = l.iter().map(|x| 1.0 / (x - sei.initial_thickness_m)).sum();
    Some(sei.resistivity_ohm_m * l.len() as f64 / (area * conductance))
}

/// Give this cell an empty plated-lithium store at every negative node: the reaction runs
/// from the next step on.
pub(crate) fn start_plating(s: &mut DfnState) {
    let n_n = s.c_neg.len();
    s.plating = Some(PlatedLithium {
        reversible_mol_m2: vec![0.0; n_n],
        dead_mol_m2: vec![0.0; n_n],
    });
}

/// The lithium \[mol\] plated on this cell's negative electrode, `(reversible, dead)`, or
/// `None` on a cell that runs no plating reaction: each node's store times its share of the
/// particle interface, `a_s·(L/n)·A`.
#[must_use]
pub(crate) fn plated_lithium_mol(s: &DfnState, spm: &SpmParams) -> Option<(f64, f64)> {
    let pl = s.plating.as_ref()?;
    let e = &spm.negative;
    let n_n = s.c_neg.len().max(1) as f64;
    let per_node = 3.0 * e.active_volume_fraction / e.particle_radius_m * e.thickness_m / n_n
        * spm.electrode_area_m2;
    Some((
        pl.reversible_mol_m2.iter().sum::<f64>() * per_node,
        pl.dead_mol_m2.iter().sum::<f64>() * per_node,
    ))
}

/// Give this cell a fresh SEI film `l0_m` thick \[m\] at every negative node.
pub(crate) fn start_film(s: &mut DfnState, l0_m: f64) {
    s.film_thickness_m = Some(vec![l0_m; s.c_neg.len()]);
}

/// Grow the SEI film at every negative node over one aging tick of `dt_age` seconds and
/// take the lithium each node's film consumes out of that node's particle. Returns the
/// energy \[J\] that lithium carried, read against lithium metal (see
/// [`crate::FilmView::energy_last_step_j`]); `0.0` on a cell with no film.
///
/// # Per node, at that node's own potential
/// The law and its closed form are the `Spm`'s ([`crate::spm::grow_film`],
/// [`film_growth_m`]). The potential is `Δφ_i = φ_s − φ_e` at node `i` in the stored field
/// [`DfnState::u`] — the last solve's, at [`DfnState::i_last`], so it costs no solve. That
/// is PyBaMM's DFN's surface potential difference, the film's own drop included. At rest it
/// is the node's surface OCP, as on the `Spm`; under current the two models part, because
/// the `Spm` reads `U_n + η_n` with its film lumped outside (recorded in the slice D note).
///
/// # No more lithium than the node holds
/// A tick stops at the lithium its particle's emptiest shell has. The potential includes the
/// film's own drop, so on a hard cold charge a thick film raises its own growth, exponentially: one
/// 10 s tick grew the separator node's from 1.3 µm to 3e5 m, on a converged step, and took 1e11
/// times the particle's capacity out of it (−10 °C, 2C). The bound is conservation, not a model
/// of that charge; short of it nothing changes (`docs/plans/phase-13-slice-c-dfn.md`).
///
/// # Where the lithium comes from
/// Node `i`'s film takes `Z·δL_i·A_neg/(n·V̄)` moles, from every shell of that node's
/// particle alike — the `Spm`'s rule, node by node. Each node's lithium is booked at that
/// node's bulk potential after the tick, in the engine's charge units (`δn·F/κ`).
pub(crate) fn grow_film(
    s: &mut DfnState,
    spm: &SpmParams,
    dfn: &DfnParams,
    eff_r0_factor: f64,
    eff_capacity_ah: f64,
    dt_age: f64,
) -> f64 {
    let Some(sei) = spm.sei.as_ref() else {
        return 0.0;
    };
    let temp_k = s.temp_k;
    let domain = dt_age > 0.0 && temp_k > 0.0 && temp_k.is_finite();
    let n_n = s.c_neg.len();
    // A state whose film or unknowns do not span its negative is reachable only from a
    // hand-edited snapshot; `step` may not panic, so it grows nothing rather than indexing
    // off the end.
    let spans =
        s.film_thickness_m.as_ref().is_some_and(|l| l.len() == n_n) && s.u.len() >= NVAR * n_n;
    if !domain || !spans || n_n == 0 {
        return 0.0;
    }
    let sides = Sides::new(spm, dfn, temp_k, eff_r0_factor, eff_capacity_ah);
    let e = &spm.negative;
    let c_max = e.c_max_mol_per_m3;
    let geo = Geometry::of(spm, e);
    let (area, volume) = (geo.area_m2 / n_n as f64, geo.volume_m3 / n_n as f64);
    let mut energy = 0.0;
    for node in 0..n_n {
        let dphi = s.u[NVAR * node + PHIS] - s.u[NVAR * node + PHIE];
        let Some(l) = s.film_thickness_m.as_mut().and_then(|l| l.get_mut(node)) else {
            continue;
        };
        let mut dl = film_growth_m(sei, spm.t_ref_k, temp_k, *l, dphi, dt_age);
        let prof = &mut s.c_neg[node];
        let mut moles = sei.li_per_sei * dl * area / sei.partial_molar_volume_m3_per_mol;
        let mut dc = moles / volume;
        let held = prof.iter().copied().fold(f64::INFINITY, f64::min).max(0.0);
        // An overflowed growth, infinite or NaN, is bounded too.
        if dc.is_nan() || dc > held {
            dc = held;
            moles = dc * volume;
            dl = moles * sei.partial_molar_volume_m3_per_mol / (sei.li_per_sei * area);
        }
        *l += dl;
        for c in prof.iter_mut() {
            *c -= dc;
        }
        let x = mean_concentration(prof) / c_max;
        energy += moles * FARADAY_C_PER_MOL / sides.kappa * energy_potential(e, x, spm.t_ref_k);
    }
    energy
}

/// The cell's equilibrium voltage \[V\] at the chemistry's declared empty — where the
/// reversal ramp starts. The same point as [`crate::spm`]'s: both models read their OCPs
/// from `[spm]`.
#[must_use]
fn empty_voltage(spm: &SpmParams, temp_k: f64) -> f64 {
    ocp_at(&spm.positive, spm.positive.stoich_max, temp_k, spm.t_ref_k)
        - ocp_at(&spm.negative, spm.negative.stoich_min, temp_k, spm.t_ref_k)
}

/// How far below [`empty_voltage`] the ramp has taken the reversal at deficit `d` \[V\].
/// Exactly `0.0` at `d <= 0`.
#[must_use]
fn reversal_drop(spm: &SpmParams, rev: &ReversalParams, d: f64, temp_k: f64) -> f64 {
    if d > 0.0 {
        (rev.v_per_soc * d)
            .min(empty_voltage(spm, temp_k) - rev.floor_v)
            .max(0.0)
    } else {
        0.0
    }
}

/// How a step of `dt > 0` carrying `i` divides between the solid and the reversal:
/// `(i_p, d_end)`. `edge` is [`current_window`]'s upper end, the current that takes the bulk
/// to empty over the step. With no deficit the solid carries up to it; with one it carries
/// exactly it, so what the terminals do not take out repays the deficit — the `Spm`'s rule
/// (see [`crate::spm`]'s `split`). `(i, 0.0)` everywhere inside the window.
#[must_use]
fn split(s: &DfnState, edge: f64, i: f64, dt: f64, eff_capacity_ah: f64) -> (f64, f64) {
    let per_amp = dt / (3600.0 * eff_capacity_ah);
    let d0 = s.soc_deficit;
    // A current that is not discharging cannot drive the cell past empty: at rest on an edge
    // that rounding puts a hair below zero, splitting would book that hair as a deficit.
    if d0 == 0.0 && i <= 0.0 {
        return (i, 0.0);
    }
    let i_p = if d0 > 0.0 { edge } else { i.min(edge) };
    if !i_p.is_finite() {
        return (i, d0);
    }
    // A current a rounding hair past the edge IS the edge. The pack's range reaches a cell
    // through that cell's line (`pack_current_window`), and the mapped current can land a
    // few ulps either side of the edge the cell computes for itself; booking the excess as a
    // deficit flags `SOC_CLAMPED_LOW` on a cell nothing drove past empty. Measured, Phase 11:
    // 2.6e-17 A past a 0.2065 A edge, a deficit of 5.1e-18, once the entropy tables moved the
    // cell's temperature by a kelvin. Eight ulps of the edge, and only from no deficit.
    let i_p = if d0 == 0.0 && i > i_p && i - i_p <= 8.0 * f64::EPSILON * i_p.abs() {
        i
    } else {
        i_p
    };
    let d_end = d0 + (i - i_p) * per_amp;
    if d_end < 0.0 {
        (i + d0 / per_amp, 0.0)
    } else {
        (i_p, d_end)
    }
}

/// The cell's end-of-step voltage and slope `(V, r)` at current `i`, given the solve at the
/// solid's share `i_p` and the deficit `d_end` the step ends on. Inside the window that is
/// the solve's own pair, bit for bit. Past it the curve continues from the solid's along
/// the solid's own tangent — the cell's resistance at that operating point, so no constant
/// of its own — and down the reversal ramp.
#[must_use]
#[allow(clippy::too_many_arguments)]
fn past_edge(
    spm: &SpmParams,
    rev: &ReversalParams,
    temp_k: f64,
    r0: f64,
    solved: &Solved,
    i: f64,
    i_p: f64,
    d_end: f64,
    dt: f64,
    eff_capacity_ah: f64,
) -> (f64, f64) {
    if i_p == i && d_end == 0.0 {
        return (solved.v_terminal, solved.r_tangent);
    }
    let drop = reversal_drop(spm, rev, d_end, temp_k);
    let per_amp = dt / (3600.0 * eff_capacity_ah);
    let ramp = if d_end > 0.0 && rev.v_per_soc * d_end < empty_voltage(spm, temp_k) - rev.floor_v {
        rev.v_per_soc * per_amp
    } else {
        0.0
    };
    // Past the edge the reversal carries what the solid does not, across the same
    // interfaces, so it is charged their kinetics — read at the chemistry's empty, which
    // depends on no step length (the solve's own tangent carries the electrolyte's and the
    // equilibrium's change across the step, and drifted with `dt`).
    let kin = |x: f64| crate::spm::kinetics_at_empty_v(spm, temp_k, r0, eff_capacity_ah, x);
    let h = 1.0e-6 * eff_capacity_ah;
    let r = -(kin(i + h) - kin(i - h)) / (2.0 * h);
    (
        solved.v_terminal + (kin(i) - kin(i_p)) - drop,
        floor_r(r + ramp),
    )
}

/// Equilibrium (open-circuit) voltage \[V\] at the particles' **bulk** stoichiometry,
/// averaged across x.
///
/// Deliberately not the surface value, and deliberately not a function of the electrolyte:
/// this is the potential the cell's stored chemical energy is measured against, and every
/// gradient the load created is an overpotential the cell gets back on relaxation.
#[must_use]
fn equilibrium_voltage(s: &DfnState, spm: &SpmParams) -> f64 {
    let x = bulk_stoich(&s.c_neg, spm.negative.c_max_mol_per_m3);
    let y = bulk_stoich(&s.c_pos, spm.positive.c_max_mol_per_m3);
    ocp_at(&spm.positive, y, s.temp_k, spm.t_ref_k)
        - ocp_at(&spm.negative, x, s.temp_k, spm.t_ref_k)
}

/// [`equilibrium_voltage`] at each electrode's **stored-energy** potential
/// (`spm::energy_potential`): what the heat estimate and its correction read, so the
/// entropic heat needs no separate term — `I·(U(T) − V) − I·T·∂U/∂T` is `I·(this − V)`
/// exactly. Its exact arithmetic on an electrode pair with no entropy coefficient.
#[must_use]
fn energy_voltage(s: &DfnState, spm: &SpmParams) -> f64 {
    let x = bulk_stoich(&s.c_neg, spm.negative.c_max_mol_per_m3);
    let y = bulk_stoich(&s.c_pos, spm.positive.c_max_mol_per_m3);
    energy_potential(&spm.positive, y, spm.t_ref_k)
        - energy_potential(&spm.negative, x, spm.t_ref_k)
}

/// A first-order Thévenin resistance \[ohms\] for a cell that has never been solved.
///
/// Used on exactly one step — the first — and only where the pack needs an `R` before this
/// cell has a real one. Under `Demand::Current` at any topology the assigned current does
/// not depend on it at all (see [`crate::ecm::solve_current`]); what it does reach is the
/// reported terminal voltage of that first step, a `Power`/`Voltage` demand's solve, and
/// the current split in a multi-cell pack.
///
/// The estimate is the textbook porous-electrode decomposition at the cell's initial
/// uniform state: two linearized charge-transfer resistances `R·T/(α·F·i₀·A_int)`, the
/// electrolyte's ohmic path with the standard `L/3` effective length in each electrode and
/// the full `L` across the separator, the solid phase's `L/3` in each electrode, and the
/// contact resistance. It is an *estimate* and is labelled one; the cell replaces it with a
/// measured tangent the moment it takes a step.
#[must_use]
fn seed_resistance(s: &DfnState, spm: &SpmParams, dfn: &DfnParams, sides: &Sides<'_>) -> f64 {
    let mut r = sides.r_contact;
    let area = sides.area_m2;
    let rt_over_f = GAS_CONSTANT_J_PER_MOL_K * sides.temp_k / FARADAY_C_PER_MOL;
    let ce = spm.c_e_mol_per_m3;
    // The conductivity's temperature ratio at the reference concentration; exactly `1.0`
    // without the section (and at its reference temperature).
    let kappa_ratio =
        electrolyte_ratio(dfn, sides.temp_k).map_or(1.0, |r| r.conductivity(ce / 1000.0).0);
    let bulk = |profiles: &[Vec<f64>], c_max: f64| bulk_stoich(profiles, c_max) * c_max;
    for (side, dfn_e, profiles) in [
        (&sides.neg, &dfn.negative, &s.c_neg),
        (&sides.pos, &dfn.positive, &s.c_pos),
    ] {
        let c_max = side.p.c_max_mol_per_m3;
        let cs = bulk(profiles, c_max).clamp(1.0e-6 * c_max, (1.0 - 1.0e-6) * c_max);
        let i0 = side.m_ref * (ce * cs * (c_max - cs)).sqrt();
        let a_int = side.a_s * side.p.thickness_m * area;
        if i0 > 0.0 && a_int > 0.0 {
            r += rt_over_f / (side.p.charge_transfer_alpha * i0 * a_int);
        }
        // Electrolyte and solid ohmic paths, both with the uniform-reaction `L/3`.
        let kappa_e = eval_terms(&dfn.electrolyte_conductivity_terms, ce / 1000.0)
            * kappa_ratio
            * powx(dfn_e.porosity, dfn_e.bruggeman_electrolyte);
        if kappa_e > 0.0 {
            r += side.p.thickness_m / (3.0 * kappa_e * area);
        }
        if side.sigma_eff > 0.0 {
            r += side.p.thickness_m / (3.0 * side.sigma_eff * area);
        }
    }
    let kappa_sep = eval_terms(&dfn.electrolyte_conductivity_terms, ce / 1000.0)
        * kappa_ratio
        * powx(dfn.separator.porosity, dfn.separator.bruggeman_electrolyte);
    if kappa_sep > 0.0 {
        r += dfn.separator.thickness_m / (kappa_sep * area);
    }
    r
}

/// This cell's Thévenin line `(E, R)` for the pack's solve: the tangent its own last solve
/// produced, or a seed if it has never taken one.
///
/// # This is the *start* of the pack's iteration, not its answer
/// The line stored in [`DfnState::tangent`] is tangent to the curve at the current the cell
/// carried over the previous step, so it is where the pack's first pass linearizes and
/// nothing more. [`probe_at`] is what the iteration then measures that pass against, and it
/// re-solves. This function stays a pure function of state so that `SourceCache` can
/// memoise it; the probe deliberately is not one.
///
/// # Purity
/// A pure function of cell state and the two scale factors, which is what lets
/// [`crate::pack`]'s `SourceCache` memoise it — the tangent is *state*, exactly as
/// [`crate::SpmState::i_last`] is.
#[must_use]
pub(crate) fn source(
    s: &DfnState,
    spm: &SpmParams,
    dfn: &DfnParams,
    eff_r0_factor: f64,
    eff_capacity_ah: f64,
) -> (f64, f64) {
    if let Some(line) = s.tangent {
        return line;
    }
    let sides = Sides::new(spm, dfn, s.temp_k, eff_r0_factor, eff_capacity_ah);
    (
        equilibrium_voltage(s, spm),
        seed_resistance(s, spm, dfn, &sides),
    )
}

/// The stored line [`source`] returns, evaluated at `i` \[A, discharge-positive\].
///
/// **Not the curve** — [`probe_at`] is the curve, and it costs a solve. This is the cheap
/// readout, used where a caller wants the cell's own claim about itself without asking it
/// to integrate a step: [`overpotential_v`] reads it at [`DfnState::i_last`], which is the
/// current the state it is decomposing was produced by.
#[must_use]
pub(crate) fn terminal_v(
    s: &DfnState,
    spm: &SpmParams,
    dfn: &DfnParams,
    eff_r0_factor: f64,
    eff_capacity_ah: f64,
    i: f64,
) -> f64 {
    let (e, r) = source(s, spm, dfn, eff_r0_factor, eff_capacity_ah);
    e - i * r
}

/// Evaluate this cell's real `V(i)` over a step of length `dt`, and take the tangent there:
/// returns `(V, (E, R))` with `E = V + i·R` so the line passes through the point solved.
///
/// This is the whole of Phase 7 slice C. The pack's nonlinear iteration measures its
/// aggregate against each cell's curve and re-linearizes there; until this existed a DFN
/// answered with the line [`source`] had already handed over, so the residual was zero by
/// construction and the iteration exited on its first pass with nothing to chase.
///
/// # It costs a full solve, and that is the honest price
/// For an SPM, `V(i)` is a handful of table lookups and [`crate::spm::source_at`] takes its
/// tangent by central difference — three evaluations. **For a DFN, `V(i)` is a coupled
/// nonlinear solve**, so the same contract would have cost three of them per cell per pass.
/// It costs one instead: the tangent comes off the *same* factorised Jacobian as a
/// sensitivity solve (see [`solve`]), which is one back-substitution rather than a second
/// and third solve. That is why `(V, (E, R))` is returned together rather than through two
/// calls — two calls at the same current would be two solves, and the pack asks for both.
///
/// # Why no flag channel
/// A probe's own Newton can fail exactly as [`advance`]'s can, and this returns no
/// [`EventFlags`]. It does not need to: the pack probes the converged pass at the same
/// current it then hands `advance` — bit-for-bit, which `pack::step` pins with a
/// `debug_assert` — and this function and `advance` build the same [`setup_for`] from the
/// same state, so the failing solve is the one `advance` raises the flag for. Probes on
/// *intermediate* iterates are deliberately not reported, on the same reasoning that keeps
/// the pack's protection flags a per-pass binding rather than an accumulator: an
/// intermediate operating point the converged answer does not visit did not happen.
///
/// Under `hold` that identity needs the pack's own hold as well. A held probe solves at
/// the range's edge while `advance` runs at the current the split gave; the two agree
/// because a voltage or power demand's pack current is held to the range too, so every
/// cell's split current is already inside its own and the probe's clamp does nothing. One
/// exception remains, where the pack widens its range to take zero in (see
/// `pack_current_window`): a group circulating so hard that no pack current keeps every cell
/// inside. There `advance` can run where no probe did.
///
/// The other case that used to be one — a cell resting past an edge, whose own range stops
/// short of zero — decided a solve once measured: a mismatched `Dfn` pair charged past full in
/// one one-hour step, then held at 4.2 V, had every probe clamped to its cells' edges, the same
/// line every pass, and stalled unconverged. So a held probe is clamped to its range **widened
/// to take zero in**, as the pack's is (`docs/plans/dfn-hold-past-edge.md`).
///
/// # `hold`: a voltage or power demand's probes stay inside the cell's range
/// With `hold`, a probe outside [`current_window`] — widened to take zero in, so a cell already
/// past an edge may rest or move back towards inside, never further out — is taken at the
/// nearest edge of it —
/// the voltage and the tangent both — as [`crate::spm::probe_at`] does for its own range,
/// and for the same reason: those are the demands whose current the engine, not the
/// caller, chooses, and past the range the cell's Newton does not converge and its curve
/// is noise. Measured, one-hour holds on the shipped LG M50: 269 of 405 finished
/// unconverged, the worst at 1e179 K, before any of `docs/plans/dfn-long-step-holds.md`.
/// A current demand's probes are never held: its caller chose the current.
///
/// # Past empty
/// The solve runs at the solid's share of `i` — all of it inside the range, at most the range's
/// upper end past it — and the curve continues from there by the electrodes' kinetics at the
/// chemistry's empty ([`crate::spm::kinetics_at_empty_v`]) and down the reversal ramp. Not the
/// solve's own tangent: over a step that carries the equilibrium voltage's and the
/// electrolyte's change across it, and the voltage past empty then moved with `dt` (−0.85 V at
/// a minute, −0.50 at ten seconds). See `docs/plans/porous-reversal.md`.
///
/// # `dt <= 0` does not reach the solver
/// A zero-length probe step is how this repo reads an instantaneous voltage, and the
/// backward-Euler mass rows carry `(c − c_old)/dt`. So a non-positive or `NaN` `dt` — which
/// [`advance`] already refuses, without ever having had to survive it below — answers with
/// the stored line instead. That is the right answer as well as the safe one: no time
/// passes, so there is no transient to solve, and the cell reports what its last real solve
/// concluded. The `NaN` test is spelled out rather than folded into a negated comparison,
/// which is [`advance`]'s spelling and the one clippy accepts.
#[must_use]
// `hold` is the eighth, as it is the `Spm`'s seventh; `advance`'s reasoning for keeping the
// list flat applies here too.
#[allow(clippy::too_many_arguments)]
pub(crate) fn probe_at(
    s: &DfnState,
    spm: &SpmParams,
    dfn: &DfnParams,
    rev: &ReversalParams,
    eff_r0_factor: f64,
    eff_capacity_ah: f64,
    i: f64,
    dt: f64,
    hold: bool,
) -> (f64, (f64, f64)) {
    let stored = |s: &DfnState| {
        let line = source(s, spm, dfn, eff_r0_factor, eff_capacity_ah);
        (line.0 - i * line.1, line)
    };
    if dt.is_nan() || dt <= 0.0 {
        return stored(s);
    }
    let sides = Sides::new(spm, dfn, s.temp_k, eff_r0_factor, eff_capacity_ah);
    let grid = Grid::of(spm, dfn, &sides, s);
    if grid.n() == 0 || grid.n() != s.c_e.len() {
        // A grid that does not describe the state it came from, reachable only from a
        // hand-edited snapshot. `advance` does nothing on it rather than indexing off the
        // end; the matching answer here is the line, not a solve over a bad grid.
        return stored(s);
    }
    let window = current_window(s, &sides, dt);
    // Held to the range widened to take zero in, the pack's own rule (`pack_current_window`):
    // a cell past an edge may carry anything between rest and its range, never further out.
    let i = match window {
        Some((lo, hi)) if hold => i.clamp(lo.min(0.0), hi.max(0.0)),
        _ => i,
    };
    let edge = window.map_or(f64::INFINITY, |(_, hi)| hi);
    let (i_p, d_end) = split(s, edge, i, dt, eff_capacity_ah);
    let solved = if s.plating.is_some() {
        // The same march `advance` will run, on a copy: a probe books nothing.
        let mut copy = s.clone();
        march(&mut copy, spm, dfn, &sides, &grid, i_p, dt).solved
    } else {
        let mut setup = setup_for(s, spm, dfn, &sides, &grid, dt);
        solve_or_set_aside(s, &mut setup, i_p, dt)
    };
    let (v, r) = past_edge(
        spm,
        rev,
        s.temp_k,
        eff_r0_factor,
        &solved,
        i,
        i_p,
        d_end,
        dt,
        eff_capacity_ah,
    );
    (v, (v + i * r, r))
}

/// [`current_window`] for the pack: the same range, built from the cell's scale factors,
/// and `None` on a step where no time passes.
#[must_use]
pub(crate) fn step_current_window(
    s: &DfnState,
    spm: &SpmParams,
    dfn: &DfnParams,
    eff_r0_factor: f64,
    eff_capacity_ah: f64,
    dt: f64,
) -> Option<(f64, f64)> {
    if dt.is_nan() || dt <= 0.0 {
        return None;
    }
    let sides = Sides::new(spm, dfn, s.temp_k, eff_r0_factor, eff_capacity_ah);
    current_window(s, &sides, dt)
}

/// The range of current \[A, discharge-positive\] over which a step of `dt` seconds leaves
/// both electrodes' **bulk** lithium between the stoichiometries the chemistry calls empty
/// and full: `(lo, hi)`, or `None` when that range is empty or not finite. On a cell already
/// past an edge it does not contain zero; the pack widens its own range to take zero in
/// (see `pack_current_window`).
///
/// # Closed form, from conservation alone
/// A converged step moves exactly `i·dt/F` moles of lithium (scaled by `κ`) out of the
/// negative electrode's solid and into the positive's, however the reaction is spread
/// through each electrode: the solid charge rows sum to `Σ a_s·h·j = ±i_app`, and the
/// backward-Euler diffusion conserves each particle's content up to the flux it is handed.
/// So each electrode's end-of-step bulk concentration is affine in `i`,
/// `c̄_end = c̄_now ∓ 3·dt·κ·i / (F·A·a_s·R_p·L)`, and each gives one interval.
///
/// # Why the edges are the chemistry's empty and full
/// The edges are each electrode's `stoich_min` and `stoich_max` — the stoichiometries
/// `[spm]` already declares as 0 % and 100 %, extracted with the rest of the set — so the
/// range adds no constant of its own. Two other edges were measured and refused:
///
/// * **Conservation's own, `(0, c_max)`** — the most lithium an electrode can give or
///   take. Its edge is a point the cell's Newton cannot converge on (a solid emptied to
///   its last mole puts every surface far past its range), and a demand the cell cannot
///   meet stops exactly there: a 98 % cell held at 2.5 V for an hour was committed at the
///   edge's 5.45 A and returned a state that does not conserve lithium.
/// * **None** — the unheld solve, whose failures this range exists to stop.
///
/// Holding a voltage demand to this range never excludes its answer: a hold is clamped
/// into `[v_min, v_max]`, and under load the terminal reaches those before the bulk
/// reaches the stoichiometry at which the *resting* voltage does. A power demand the cell
/// cannot meet stops at empty — at about `v_min`, rather than on the collapse past it.
///
/// # A bound on the bulk, not on the surface
/// A particle's surface leaves its range before its mean does, and a reaction front
/// saturates one node before the electrode's average moves much. So a current inside
/// this range can still reach the kinetics clamp, and does, at the high-rate cut-offs the
/// goldens run through; at a long step, where the particles have time to even out, the
/// two are close. See `docs/plans/dfn-long-step-holds.md`.
#[must_use]
fn current_window(s: &DfnState, sides: &Sides<'_>, dt: f64) -> Option<(f64, f64)> {
    // `sign` is the direction a discharge moves this electrode's bulk: out of the negative
    // (`−1`), into the positive (`+1`).
    let side = |profiles: &[Vec<f64>], sd: &Side<'_>, sign: f64| {
        let c_max = sd.p.c_max_mol_per_m3;
        let now = bulk_stoich(profiles, c_max) * c_max;
        let per_amp = sign * 3.0 * dt * sides.kappa
            / (FARADAY_C_PER_MOL
                * sides.area_m2
                * sd.a_s
                * sd.p.particle_radius_m
                * sd.p.thickness_m);
        let at_edge = |edge: f64| (edge - now) / per_amp;
        let (x, y) = (
            at_edge(sd.p.stoich_min * c_max),
            at_edge(sd.p.stoich_max * c_max),
        );
        (x.min(y), x.max(y))
    };
    let (n_lo, n_hi) = side(&s.c_neg, &sides.neg, -1.0);
    let (p_lo, p_hi) = side(&s.c_pos, &sides.pos, 1.0);
    let (lo, hi) = (n_lo.max(p_lo), n_hi.min(p_hi));
    (lo.is_finite() && hi.is_finite() && lo < hi).then_some((lo, hi))
}

/// Total overpotential \[V\], discharge-positive: everything between the equilibrium
/// voltage at bulk stoichiometry and the terminal that is **not** the instantaneous ohmic
/// drop.
///
/// For this model that is the concentration overpotential in both solid phases *and* in
/// the electrolyte, plus the two Butler–Volmer overpotentials, plus the electrolyte's own
/// ohmic drop — which on the shipped set at 3C is 668 mV of it. Evaluated at
/// [`DfnState::i_last`], the current the state it reads was produced by.
#[must_use]
pub(crate) fn overpotential_v(
    s: &DfnState,
    spm: &SpmParams,
    dfn: &DfnParams,
    eff_r0_factor: f64,
    eff_capacity_ah: f64,
) -> f64 {
    let i = s.i_last;
    let v = terminal_v(s, spm, dfn, eff_r0_factor, eff_capacity_ah, i);
    let sides = Sides::new(spm, dfn, s.temp_k, eff_r0_factor, eff_capacity_ah);
    equilibrium_voltage(s, spm) - v - i * sides.r_contact
}

/// Mean **surface** stoichiometry of one electrode's particles across x — the exact
/// sibling of [`bulk_stoich`], over the same nodes, reduced the same way.
///
/// # The sameness of the reduction is the whole point
/// Each particle's surface comes from the same expression [`particle_map`] built its
/// affine map with: the stored profile extrapolated a half-shell out along the flux that
/// node's own converged reaction current imposes. Because `j` and the profiles are both
/// committed from one `solve` (see [`advance`]), this reproduces the surface the solve
/// actually used, exactly, rather than approximating it.
///
/// What it must **not** be is a max or a min. Differencing an x-*extreme* against the
/// x-mean bulk differences two different spatial reductions, and nothing moves solid
/// lithium between x positions except the small reaction currents a relaxing electrolyte
/// drives — so the result carries a standing offset that rest does not remove. Measured
/// on a 3 C discharge: the extreme is still `0.028918` two hours into a rest, where the
/// mean is gone by 300 s. "Rest it and watch them converge" is only true of the mean.
fn surface_stoich(
    profiles: &[Vec<f64>],
    e: &ElectrodeParams,
    d_s: f64,
    u: &[f64],
    first_node: usize,
    kappa: f64,
) -> f64 {
    if profiles.is_empty() {
        return 0.0;
    }
    let sum: f64 = profiles
        .iter()
        .enumerate()
        .map(|(i, prof)| {
            let j_surf = u[NVAR * (first_node + i) + JJ] * kappa / FARADAY_C_PER_MOL;
            c_surface(prof, e.particle_radius_m, d_s, j_surf)
        })
        .sum();
    sum / profiles.len() as f64 / e.c_max_mol_per_m3
}

/// Bulk minus surface stoichiometry on each electrode, `(negative, positive)`, both on
/// the window [`soc`] uses and both **discharge-positive**.
///
/// The porous-electrode twin of [`crate::spm::surface_gap`] — read that doc for why the
/// quantity is a difference rather than a level, and why resistance growth does not
/// enter. The only difference here is that both sides are averaged over x as well as
/// over r, exactly as [`soc`] is, because a DFN has a lithium distribution through the
/// electrode and not just through a particle.
///
/// # What this does not report
/// The **spread** across x — how differently the node at the separator and the node at
/// the current collector are behaving — is the quantity that actually separates this
/// model from a single particle, whose spread is structurally zero. It is deliberately
/// not here: it does not relax on a timescale a reader can watch (still `0.0589` on the
/// negative two hours into a rest, where this gap is zero inside 600 s), so it needs a
/// lesson of its own rather than a second number beside this one.
#[must_use]
pub(crate) fn surface_gap(
    s: &DfnState,
    spm: &SpmParams,
    dfn: &DfnParams,
    eff_capacity_ah: f64,
) -> (f64, f64) {
    let sides = Sides::new(spm, dfn, s.temp_k, 1.0, eff_capacity_ah);
    let grid = Grid::of(spm, dfn, &sides, s);
    if grid.n() == 0 || grid.n() != s.c_e.len() || s.u.len() < NVAR * grid.n() {
        // A grid that does not describe the state it came from, or an unknown vector that
        // does not span it — both reachable only from a hand-edited snapshot, and both
        // guarded here for the reason `advance` guards the first: this may not index off
        // the end of a bad state. `0.0` is the honest answer to "how far is the surface
        // from the bulk" on a state whose surface cannot be located at all.
        return (0.0, 0.0);
    }
    let n = &spm.negative;
    let p = &spm.positive;
    (
        cell_window_fraction_neg(s, spm, bulk_stoich(&s.c_neg, n.c_max_mol_per_m3))
            - cell_window_fraction_neg(
                s,
                spm,
                surface_stoich(&s.c_neg, n, sides.neg.d_s, &s.u, 0, sides.kappa),
            ),
        window_fraction_pos(bulk_stoich(&s.c_pos, p.c_max_mol_per_m3), p)
            - window_fraction_pos(
                surface_stoich(
                    &s.c_pos,
                    p,
                    sides.pos.d_s,
                    &s.u,
                    grid.first_pos(),
                    sides.kappa,
                ),
                p,
            ),
    )
}

/// Heat generated inside this cell \[W\] at current `i`, given the terminal voltage
/// `v_terminal` the pack's solve produced for it.
///
/// Same two terms and the same general form as [`crate::spm::heat_w`]: irreversible
/// `I·(U_eq − V)`, which is the whole overpotential heat with no `I²R0 + I·ΣV_rc`
/// decomposition available, plus the entropic `−I·T·∂U/∂T` assembled from the two
/// half-cell coefficients.
///
/// An **estimate**, read at the start-of-step equilibrium voltage against the end-of-step
/// node, and so wrong at a long step by the equilibrium voltage's fall across it.
/// [`advance`] returns the correction the pack adds to it; see its heat section.
#[must_use]
pub(crate) fn heat_w(s: &DfnState, spm: &SpmParams, i: f64, v_terminal: f64) -> f64 {
    i * (energy_voltage(s, spm) - v_terminal)
}

/// Advance the whole cell by `dt` seconds under the current `i` the pack assigned it, and
/// record the tangent the solve produced.
///
/// Returns the SOC-clamp flags on [`crate::ecm::coulomb_step`]'s contract, plus
/// [`EventFlags::SOLVE_UNCONVERGED`] if this cell's own Newton hit [`NEWTON_ITER_CAP`]
/// without meeting [`NEWTON_TOL`], and a heat correction \[V\] (below). The last value is what
/// the outlets past full carried over the step \[A·s, `<= 0` charging\]: `(deposition, oxidation)`.
///
/// # Past full
/// Since Phase 13 slice C (`docs/plans/phase-13-slice-c-dfn.md`) no node's particle is charged
/// past its edge: the negative's surface stops at full and the positive's at empty, node by node
/// inside the one solve ([`System::held`]), and the rest deposits as metal at the full negative
/// (or plates, on a cell running that reaction) or oxidises the electrolyte at the positive,
/// which also runs by potential above its onset. [`EventFlags::SOC_CLAMPED_HIGH`] says the
/// *readout* left its window or an outlet carried charge.
///
/// # Past empty
/// Since `docs/plans/porous-reversal.md` the solid carries no more than the current that takes
/// its bulk to the chemistry's empty over the step ([`current_window`]'s upper end); the rest
/// goes into [`DfnState::soc_deficit`] down the `[reversal]` ramp, and a charge repays it before
/// it reaches the solid. The third value returned is the reversal's share of the heat \[W\],
/// `i_d·(OCV_d − U_eq)` at the end of the step, which `i·(U_eq − V)` cannot express — exactly
/// `0.0` on a step with no current past the edge. The stored tangent is the continuation's
/// own line, so a read where no time passes divides the current the way the step did.
///
/// A zero-length probe step mutates nothing at all — no solve, no tangent, no `i_last`.
/// That is the same contract [`crate::spm::advance`] holds, and the suite is full of probe
/// steps that depend on it.
///
/// # The heat correction
/// The pack's heat estimate is [`heat_w`], `i·(U_eq,start − v_node)`, and `v_node` is the
/// step's **last** instant. So it booked the fall of the equilibrium voltage across the
/// step — stored energy leaving through the terminals, not heat — as heat: a 1S1P LG M50 at
/// C/5 rose 3.7 K in one hour-long step against 1.06 K in 3600 one-second ones, and a
/// half-hour 1C step 55 K against 18.4 K. The second value returned is what turns that
/// estimate into `i·(U_eq,end − V_end)`: the overpotential at the end of the step, read off
/// this cell's own converged-or-last solve rather than off the node, for the reason
/// [`crate::spm::advance`] gives (the node is on the curve only when the pack converged).
/// The pack adds `i` times it to the heat it reports **and** to the heat the thermal
/// network integrates — one value for both, unlike the `Spm`'s two.
///
/// The network is handed the end-of-step overpotential, not a step mean, on measurement.
/// A `Dfn`'s overpotential builds within seconds of a current change, so the step's first
/// instant is unrepresentative of the rest of it: a trapezoid through a start-of-step solve
/// at the same current — the `Spm`'s rule, at the price of a second solve — read 0.86 K and
/// 15.4 K for the two cases above, where the end alone reads 1.03 K and 18.9 K. See
/// `docs/plans/dfn-end-of-step-heat.md`.
///
/// Exactly `0.0` on a zero-length step, which keeps a probe step bit-for-bit what it was.
#[must_use]
// `v_node` is the eighth, and it is the pack's estimate the correction answers to; the
// caller's argument in `CellModel::advance` for keeping the list flat applies here too.
#[allow(clippy::too_many_arguments)]
pub(crate) fn advance(
    s: &mut DfnState,
    spm: &SpmParams,
    dfn: &DfnParams,
    rev: &ReversalParams,
    i: f64,
    dt: f64,
    eff_r0_factor: f64,
    eff_capacity_ah: f64,
    v_node: f64,
) -> (EventFlags, f64, f64, (f64, f64), f64, (f64, f64)) {
    let mut flags = EventFlags::empty();
    let nothing = (0.0, 0.0);
    if dt.is_nan() || dt <= 0.0 {
        return (flags | soc_flags(s, spm), 0.0, 0.0, nothing, 0.0, nothing);
    }
    let sides = Sides::new(spm, dfn, s.temp_k, eff_r0_factor, eff_capacity_ah);
    let grid = Grid::of(spm, dfn, &sides, s);
    if grid.n() == 0 || grid.n() != s.c_e.len() {
        // Only reachable from a hand-edited snapshot; `step` may not panic, so a grid that
        // does not describe the state it came from does nothing rather than indexing off
        // the end of it.
        return (flags | soc_flags(s, spm), 0.0, 0.0, nothing, 0.0, nothing);
    }
    // The same division [`probe_at`] read the curve with: `(i, 0.0)` inside the window.
    let edge = current_window(s, &sides, dt).map_or(f64::INFINITY, |(_, hi)| hi);
    let (i_p, d_end) = split(s, edge, i, dt, eff_capacity_ah);

    // What the pack's heat estimate reads as the equilibrium voltage, and so what the
    // correction below has to take back out: the start of the step, before `commit`.
    let u_start = energy_voltage(s, spm);
    // The bulk path the reversible mean integrates along, on a chemistry with an entropy
    // coefficient (Phase 11); nothing is read without one.
    let entropic =
        crate::spm::has_entropic(&spm.negative) || crate::spm::has_entropic(&spm.positive);
    let bulk_start = if entropic {
        (
            bulk_stoich(&s.c_neg, spm.negative.c_max_mol_per_m3),
            bulk_stoich(&s.c_pos, spm.positive.c_max_mol_per_m3),
        )
    } else {
        (0.0, 0.0)
    };
    // A plating cell is marched through its sub-steps, committed and booked as it goes; every
    // other cell is one solve, committed below exactly as it always was.
    let marched = s
        .plating
        .is_some()
        .then(|| march(s, spm, dfn, &sides, &grid, i_p, dt));
    // The outlets past full: the deposition, and the oxidation at the end and over the step.
    let mut i_dep = 0.0;
    let (solved, in_range, plating_w, i_ox) = match marched {
        Some(m) => {
            // On a reaction cell the flag is the reaction's: lithium plated on this step
            // (`docs/plans/phase-12-slice-c-health.md`). A zero-length step returned above,
            // plating nothing, so it does not raise it.
            if m.plated {
                flags |= EventFlags::PLATING_RISK;
            }
            (
                m.solved,
                m.in_range,
                Some((m.heat_end_w, m.heat_mean_w)),
                m.i_ox,
            )
        }
        None => {
            let mut setup = setup_for(s, spm, dfn, &sides, &grid, dt);
            let solved = solve_or_set_aside(s, &mut setup, i_p, dt);
            let in_range = surfaces_in_range(&setup, &solved.u);
            let (dep, ox) = book_outlets(s, &setup, &solved.u, i_p, dt);
            commit(s, &setup, &solved);
            i_dep = dep;
            (solved, in_range, None, (ox, ox))
        }
    };
    if !solved.converged {
        flags |= EventFlags::SOLVE_UNCONVERGED;
    }
    if !in_range {
        flags |= EventFlags::SURFACE_OUT_OF_RANGE;
    }
    let (v_end, r_end) = past_edge(
        spm,
        rev,
        s.temp_k,
        eff_r0_factor,
        &solved,
        i,
        i_p,
        d_end,
        dt,
        eff_capacity_ah,
    );

    s.i_last = i;
    s.soc_deficit = d_end;
    s.tangent = Some((v_end + i * r_end, r_end));
    let u_end = energy_voltage(s, spm);
    let at_end = u_end - v_end;
    // The reversal channel's share of the heat: what `i·(U_eq − V)` misbooks when part of
    // the current is not the solid's. See [`crate::spm::advance`].
    let i_d = i - i_p;
    let rev_at = |u: f64| {
        if i_d == 0.0 {
            0.0
        } else {
            i_d * (empty_voltage(spm, s.temp_k) - reversal_drop(spm, rev, d_end, s.temp_k) - u)
        }
    };
    // The plating reaction's share, `I_pl·U_n`: the pack's `i·(U_eq − V)` books plating's
    // charge as if it intercalated, at `U_p − U_n`, and plated lithium is lithium metal, at
    // `U_p − 0`. Folded into the reversal's slot — heat `i·(U_eq − V)` cannot express — and
    // only on a plating cell, so no other cell's sum moves.
    let rev_w = rev_at(u_end);
    let (rev_w, rev_mean) = match plating_w {
        Some((end, mean)) => (rev_w + end, rev_at(u_end) + mean),
        None => (rev_w, rev_w),
    };
    // The outlets past full, booked as the other porous models book them: deposited lithium is
    // metal at 0 V, `I_dep·U_n` as plating's; the oxidation takes nothing out of the positive,
    // so what `i·(U_eq − V)` counts as stored there is heat, `−I_ox·U_p`. The instant in the
    // stored-energy form, the mean in the form `U(T)` splits into with an entropy coefficient.
    let outlets = i_dep != 0.0 || i_ox.1 != 0.0;
    let (rev_w, out_mean) = if outlets {
        let x = bulk_stoich(&s.c_neg, spm.negative.c_max_mol_per_m3);
        let y = bulk_stoich(&s.c_pos, spm.positive.c_max_mol_per_m3);
        let at = |e: &ElectrodeParams, z: f64| ocp_at(e, z, s.temp_k, spm.t_ref_k);
        let stored = |e: &ElectrodeParams, z: f64| energy_potential(e, z, spm.t_ref_k);
        let end = i_dep * stored(&spm.negative, x) - i_ox.0 * stored(&spm.positive, y);
        let mean = if entropic {
            i_dep * at(&spm.negative, x) - i_ox.1 * at(&spm.positive, y)
        } else {
            i_dep * stored(&spm.negative, x) - i_ox.1 * stored(&spm.positive, y)
        };
        (rev_w + end, mean)
    } else {
        (rev_w, 0.0)
    };
    let outlet_as = (i_dep * dt, i_ox.1 * dt);
    let mut flags = flags | soc_flags(s, spm);
    if i_dep < 0.0 || i_ox.1 < 0.0 {
        flags |= EventFlags::SOC_CLAMPED_HIGH;
    }
    if !entropic {
        // The end alone, for the instant and for the step (`docs/plans/dfn-end-of-step-heat.md`).
        return (
            flags,
            at_end - (u_start - v_node),
            at_end - (u_start - v_node),
            (
                rev_w,
                if outlets {
                    rev_mean + out_mean
                } else {
                    rev_mean
                },
            ),
            0.0,
            outlet_as,
        );
    }
    // With an entropy coefficient the step's heat splits: the irreversible part still read at
    // the end (its overpotential builds within seconds), but of `U(T) − V`; the reversible
    // part exactly, from the bulk path — it moves with the charge passed, and no endpoint
    // follows it over a long step. The instant keeps the stored-energy form.
    let u_end_t = equilibrium_voltage(s, spm);
    let bulk_end = (
        bulk_stoich(&s.c_neg, spm.negative.c_max_mol_per_m3),
        bulk_stoich(&s.c_pos, spm.positive.c_max_mol_per_m3),
    );
    let rev_mean = match plating_w {
        Some((_, mean)) => rev_at(u_end_t) + mean,
        None => rev_at(u_end_t),
    };
    let reversible = if outlets {
        // Each electrode's at the current its particles carried; the outlets carry none.
        -s.temp_k
            * ((i_p - i_ox.1) * entropic_mean(&spm.positive, bulk_start.1, bulk_end.1)
                - (i_p - i_dep) * entropic_mean(&spm.negative, bulk_start.0, bulk_end.0))
    } else {
        crate::spm::entropic_mean_w(
            &spm.negative,
            &spm.positive,
            s.temp_k,
            i_p,
            (bulk_start.0, bulk_end.0),
            (bulk_start.1, bulk_end.1),
        )
    };
    (
        flags,
        at_end - (u_start - v_node),
        (u_end_t - v_end) - (u_start - v_node),
        (
            rev_w,
            if outlets {
                rev_mean + out_mean
            } else {
                rev_mean
            },
        ),
        reversible,
        outlet_as,
    )
}

/// Whether every particle surface the unknowns `u` imply lies inside `[0, c_max]`. See
/// [`EventFlags::SURFACE_OUT_OF_RANGE`]. The physical bounds rather than the band
/// [`System::kinetics`] clamps to, for the reason [`crate::spm`]'s twin of this gives: a
/// surface sitting on that band's edge is a model at its margin, not a particle past full.
#[must_use]
fn surfaces_in_range(setup: &StepSetup<'_>, u: &[f64]) -> bool {
    let g = setup.grid;
    let in_band = |side: &Side<'_>, part: &Particle, nd: usize| {
        let c_max = side.p.c_max_mol_per_m3;
        let c_s = part.c0 + part.beta * u[NVAR * nd + JJ];
        (0.0..=c_max).contains(&c_s)
    };
    let neg = setup
        .parts_neg
        .iter()
        .enumerate()
        .all(|(nd, part)| in_band(&setup.sides.neg, part, nd));
    let pos = setup
        .parts_pos
        .iter()
        .enumerate()
        .all(|(k, part)| in_band(&setup.sides.pos, part, g.first_pos() + k));
    neg && pos
}

/// The SOC-window flags for the state as it stands.
fn soc_flags(s: &DfnState, spm: &SpmParams) -> EventFlags {
    let raw = raw_soc(s, spm);
    if raw > 1.0 {
        EventFlags::SOC_CLAMPED_HIGH
    } else if raw < 0.0 || s.soc_deficit > 0.0 {
        EventFlags::SOC_CLAMPED_LOW
    } else {
        EventFlags::empty()
    }
}

/// Test-only window onto one solve, so that the analytic Jacobian can be checked against a
/// difference quotient of the residual it claims to differentiate.
///
/// Not part of the model: nothing in `step` calls it. It exists because an analytic
/// Jacobian is the one piece of this file that can be *silently* wrong — a bad entry costs
/// Newton iterations and, past the damping, nothing else — so it needs a check that reads
/// the same two functions the solve does.
#[doc(hidden)]
pub mod probe {
    use super::{Band, DfnParams, DfnState, Grid, Sides, SpmParams, System, Transport, NVAR};

    /// The two health multipliers a cell carries into a solve.
    ///
    /// Bundled rather than passed loose because they only ever travel together — every
    /// entry point in this module takes both — and because [`jacobian_pair`] would
    /// otherwise take eight arguments.
    #[derive(Clone, Copy, Debug)]
    pub struct Health {
        /// Resistance-growth multiplier: a cell's static `r0_factor` times aging's
        /// `soh_resistance`. `1.0` is a cell in new condition.
        pub eff_r0_factor: f64,
        /// Effective capacity \[A·h\] the flux conversion divides by. Pass
        /// [`spm_capacity`] for a cell in new condition.
        pub eff_capacity_ah: f64,
    }

    /// Assemble the residual and the analytic Jacobian at one state, and return the
    /// Jacobian together with a central-difference approximation of it.
    ///
    /// Both are dense `m × m` in row-major order. `h_rel` scales the perturbation.
    ///
    /// # Why `health` is a parameter rather than the `1.0` it used to be
    /// It was hardcoded to a cell in new condition, which slice B named as half of the
    /// aging-vs-resistance-growth gap: the entries that carry the two multipliers —
    /// Butler–Volmer's, through `m_ref`, and the particle flux boundary's, through
    /// `kappa` — were never differentiated anywhere but at `1.0`. What this can say is
    /// that the analytic derivative still matches the residual's own in that regime.
    /// What it cannot say is whether the multipliers are applied *correctly*: both sides
    /// of the comparison are built from the same [`Sides`], so a factor in the wrong
    /// place moves them together. That claim belongs to a DC-resistance measurement
    /// against the shipped chemistry, and lives in `sim-data`'s `dfn_cell.rs`.
    #[must_use]
    pub fn jacobian_pair(
        s: &DfnState,
        spm: &SpmParams,
        dfn: &DfnParams,
        health: Health,
        i: f64,
        dt: f64,
        h_rel: f64,
    ) -> (usize, Vec<f64>, Vec<f64>) {
        jacobian_pair_as(s, spm, dfn, health, i, dt, h_rel, false)
    }

    /// [`jacobian_pair`] with the reaction rows solved for the potential
    /// (`potential_rows`), the form a solve near a charge edge takes.
    #[must_use]
    #[allow(clippy::too_many_arguments)]
    pub fn jacobian_pair_as(
        s: &DfnState,
        spm: &SpmParams,
        dfn: &DfnParams,
        health: Health,
        i: f64,
        dt: f64,
        h_rel: f64,
        potential_rows: bool,
    ) -> (usize, Vec<f64>, Vec<f64>) {
        let sides = Sides::new(
            spm,
            dfn,
            s.temp_k,
            health.eff_r0_factor,
            health.eff_capacity_ah,
        );
        let grid = Grid::of(spm, dfn, &sides, s);
        let (parts_neg, parts_pos) = super::particles(s, &sides, dt);
        let sys = System {
            grid: &grid,
            dfn,
            sides: &sides,
            parts_neg: &parts_neg,
            parts_pos: &parts_pos,
            c_e_old: &s.c_e,
            dt,
            i_app: i / sides.area_m2,
            kd_coef: super::kd_coef(dfn, sides.temp_k),
            film: super::Film::of(s, &sides),
            electrolyte: super::electrolyte_ratio(dfn, sides.temp_k),
            plating: super::Plating::of(s, dfn),
            edges: true,
            potential_rows,
            metal: &s.metal_mol_m2,
        };
        let m = NVAR * grid.n();
        let mut u = s.u.clone();
        u.resize(m, 0.0);
        for (idx, &c) in s.c_e.iter().enumerate() {
            u[NVAR * idx + super::CE] = c;
        }
        let mut tr: Vec<Transport> = Vec::new();
        let mut band = Band::new(m);
        sys.transports(&u, &mut tr);
        sys.jacobian(&u, &tr, &mut band);
        let mut analytic = vec![0.0; m * m];
        for row in 0..m {
            for col in 0..m {
                analytic[row * m + col] = band.get(row, col);
            }
        }
        let mut numeric = vec![0.0; m * m];
        let mut rp = vec![0.0; m];
        let mut rm = vec![0.0; m];
        let mut probe = u.clone();
        for col in 0..m {
            let orig = u[col];
            let h = h_rel * orig.abs().max(1.0);
            probe[col] = orig + h;
            sys.transports(&probe, &mut tr);
            sys.residual(&probe, &tr, &mut rp);
            probe[col] = orig - h;
            sys.transports(&probe, &mut tr);
            sys.residual(&probe, &tr, &mut rm);
            probe[col] = orig;
            for row in 0..m {
                numeric[row * m + col] = (rp[row] - rm[row]) / (2.0 * h);
            }
        }
        (m, analytic, numeric)
    }

    /// The geometric capacity of the negative electrode \[A·h\], i.e. the capacity at which
    /// the model's `κ` is exactly 1.
    #[must_use]
    pub fn spm_capacity(spm: &SpmParams) -> f64 {
        super::geometric_capacity_ah(&spm.negative, super::Geometry::of(spm, &spm.negative))
    }
}

/// Unknowns this model carries per x-node: `(c_e, φ_e, φ_s, j)`.
///
/// Public so that a caller sizing or inspecting [`DfnState::u`] — a test, or an adapter
/// reporting snapshot size — reads the layout constant rather than duplicating a `4`.
pub const UNKNOWNS_PER_NODE: usize = NVAR;
