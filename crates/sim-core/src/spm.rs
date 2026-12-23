//! Single-particle cell model (`Spm`) — the first porous-electrode model.
//!
//! One representative spherical particle per electrode, each discretised into
//! radial finite-volume shells, coupled by Butler–Volmer kinetics at their
//! surfaces and by an electrolyte held at a constant concentration. That last
//! assumption *is* the single-particle approximation; relaxing it is `Dfn`.
//!
//! # Sign convention
//! Positive current = **discharge** (out of the terminals), as everywhere else in
//! this crate. On discharge lithium leaves the negative particle and enters the
//! positive one.
//!
//! # Why the integrator is owned rather than imported
//! Radial diffusion is solved with **backward Euler on a finite-volume grid** —
//! one tridiagonal (Thomas) solve per particle per step. Two consequences, both
//! deliberate:
//!
//! * It is **unconditionally stable**, so a months-long aging fast-forward at
//!   `dt = 3600 s` needs no sub-stepping. Explicit Euler would be stable only to
//!   `dt ≈ dr²/(2·D)`, which for the shipped chemistry is ~12 s at 10 shells —
//!   fine for real time and useless for fast-forward, which is exactly the trap
//!   `CLAUDE.md`'s "same code path serves real-time stepping and months-long aging"
//!   warns about.
//! * The **entire integrator state is the concentration vector**, so
//!   snapshot/restore is bit-identical for free. An adaptive multistep solver's
//!   state is larger than its solution vector; `diffsol` was measured against this
//!   requirement and declined because the remainder is not reachable through its
//!   public API. See `docs/plans/phase-6-porous-electrodes.md`.
//!
//! # Cell vs. pack responsibilities
//! Same split as [`crate::ecm`]: [`source`] hands the pack a linear Thévenin for
//! its solve and [`advance`] moves the state under the current the pack assigned.
//! The difference is that an SPM's `V(i)` is *nonlinear within a step* — through
//! both Butler–Volmer overpotentials and through the surface concentrations, which
//! the flux boundary condition shifts — so the source is a **tangent** rather than
//! an exact equivalent. Phase 6 slice C2 lets the pack solve that tangent once, at
//! the previous step's current; slice D iterates it. The curve the iteration solves on
//! is the **end-of-step** one — the particles diffused over the step under the current
//! being tried — which is what keeps a parallel group and a voltage hold stable at long
//! steps. See [`probe_at`] and `docs/plans/spm-end-of-step.md`.

use serde::{Deserialize, Serialize};

use crate::aging::GAS_CONSTANT_J_PER_MOL_K;
use crate::chem::{ElectrodeParams, OcpTable, ReversalParams, SeiParams, SpmParams};
use crate::ecm::interp1;
use crate::flags::EventFlags;
use crate::math;

/// Faraday constant \[C/mol\].
///
/// provenance: `N_A · e` = `6.022_140_76e23 × 1.602_176_634e-19`, both exact by the
/// 2019 SI definitions, so this is a **defined** quantity and the digits below are
/// the exact product rather than a measurement with an uncertainty.
///
/// Spelled to the shortest decimal that round-trips to that product's nearest `f64`
/// (clippy rejects the exact `…_018_4` as excessive precision, and it is right —
/// the extra digits name the same value). Truncating further, to the commonly quoted
/// `96485.33212331`, is **not** a rounding of no consequence: that is a *different*
/// `f64`, one ULP away, and every SPM trajectory moves with it. This slice's
/// assertions are all tolerances and every one of them stayed green through exactly
/// that mistake, which is why `faraday_is_the_exact_defined_product` pins the value
/// rather than trusting the literal to stay put.
pub const FARADAY_C_PER_MOL: f64 = 96_485.332_123_310_01;

/// Largest shell count a particle may be discretised into.
///
/// Not a physical limit — it is the length of the one stack-allocated scratch row
/// the tridiagonal solve needs (see [`diffuse`]). A fixed row keeps the step
/// allocation-free, which matters because it runs per particle per cell per step;
/// the cost is that the ceiling is a constant rather than config. 64 shells is far
/// past the point where refining the grid changes an answer (slice E measures the
/// accuracy-vs-cost curve), so this bounds nothing anyone wants.
pub const MAX_SHELLS: usize = 64;

/// Smallest shell count a particle may be discretised into.
///
/// Two rather than one because a single shell has no interior gradient to resolve,
/// which is the entire reason this model exists — a 1-shell "SPM" is a coulomb
/// counter wearing Butler–Volmer kinetics, and shipping it as a porous-electrode
/// model would be the kind of quiet lie the `Spm` variant is meant to end.
pub const MIN_SHELLS: usize = 2;

/// The shell count to reach for when nothing about the scenario argues otherwise.
///
/// # Measured, not chosen
/// Slice E ran batsim against a grid- and time-converged PyBaMM SPM on the shipped
/// LG M50 parameter set (`crates/sim-data/tests/spm_golden.rs`) and swept `N`. Worst
/// terminal-voltage disagreement over a whole trajectory, in mV:
///
/// | scenario | N=5 | N=10 | **N=20** | N=40 |
/// | -------- | --- | ---- | -------- | ---- |
/// | C/5 CC   | 4.0 | 2.4  | **2.6**  | 3.4  |
/// | 1C CC    | 53.1| 24.1 | **6.7**  | 5.0  |
/// | GITT     | 30.6| 10.0 | **1.9**  | 3.0  |
///
/// The curve has a **floor at 2–3 mV**, and the floor is not the grid: it is the
/// chemistry's own OCP tables, whose piecewise-linear interpolation error the file
/// documents as 1.90 mV (graphite) and 1.88 mV (NMC). Past `N ≈ 20` a finer grid
/// resolves a radial profile more accurately and then reads it off a table that has
/// not improved, so the total does not fall — and can drift slightly up, as it does
/// at N=40. Below 20 the radial gradient is genuinely under-resolved and the 1C
/// column shows it.
///
/// Cost is linear in `N` (the diffusion solve is one Thomas sweep per particle), so
/// the spike's 0.0966 / 0.2151 / 0.4739 µs at N = 5 / 10 / 20 says a step costs what
/// its accuracy costs and nothing more. 20 is where the two curves cross.
///
/// This is a **recommendation, not a default that anything applies silently.**
/// `CellModelConfig::Spm { shells }` still requires the number, because a
/// discretisation knob that fills itself in is one a caller never has to think
/// about — and `MIN_SHELLS`/`MAX_SHELLS` bracket what it may be, not what it should
/// be.
pub const DEFAULT_SHELLS: usize = 20;

/// Per-cell single-particle-model state: two concentration profiles, a
/// temperature, and the current the tangent is taken at.
///
/// Opaque to the pack layer, exactly as [`crate::EcmState`] is — the pack reaches
/// everything it needs through [`crate::CellModel`].
///
/// # This is the whole integrator state
/// Concentrations are shell **averages** \[mol/m³\], innermost first, and the
/// finite-volume scheme is a one-step method, so these vectors plus `temp_k` are a
/// complete description of the cell. Nothing is cached, nothing is derived, and a
/// restored cell continues bit-identically. That is exit criterion 3, and it is
/// why the integrator is the one in this file.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SpmState {
    /// Negative-particle shell concentrations \[mol/m³\], innermost first.
    pub c_neg: Vec<f64>,
    /// Positive-particle shell concentrations \[mol/m³\], innermost first.
    pub c_pos: Vec<f64>,
    /// Cell temperature \[K\]. Advanced by [`crate::thermal`], exactly as the
    /// equivalent circuit's is — no cell model integrates its own temperature.
    pub temp_k: f64,
    /// Current \[A, discharge-positive\] this cell carried over the previous step.
    ///
    /// **State, not a cache.** It is the operating point the Thévenin tangent in
    /// [`source`] is taken at, so it decides the next step's trajectory and has to
    /// survive a snapshot like anything else. A cold cell starts at `0.0`, which is
    /// where a resting cell's tangent belongs.
    pub i_last: f64,
    /// Charge drawn past empty, as a fraction of the cell's effective capacity — the
    /// porous-electrode sibling of [`crate::EcmState::soc_deficit`], with the same
    /// invariant: `> 0.0` only while both particles' **bulk** sits at the chemistry's
    /// empty. Past that edge the particles carry no more discharge; the rest of the
    /// current is carried here, and the cell's voltage falls down the chemistry's
    /// `[reversal]` ramp from its own equilibrium voltage at empty. A charge repays it
    /// before it reaches the particles. See `docs/plans/porous-reversal.md`.
    #[serde(default)]
    pub soc_deficit: f64,
    /// The share of [`Self::i_last`] \[A\] the reversal carried rather than the particles:
    /// `i_last − i_p`. **State, for the reason `i_last` is**: a read of this cell where no
    /// time passes — the pack's end-of-step report, a zero-length probe — has to divide a
    /// current the way the step that produced the state divided it, or it reports a voltage
    /// the step never had. Exactly `0.0` on every cell never driven past its edge.
    #[serde(default)]
    pub i_reversal_last: f64,
    /// Thickness \[m\] of the SEI film on the negative particle, or `None` on a cell whose
    /// pack does not grow one ([`crate::CalendarModel::Film`] is not selected).
    ///
    /// **`None` is not a zero-thickness film.** A fresh film is the chemistry's
    /// `[spm.sei].initial_thickness_m`; only its growth past that costs lithium and adds
    /// resistance, so a fresh filmed cell answers bit for bit what a film-less one does
    /// until its first aging tick. `None` is the cell model without the mechanism, and every
    /// expression the film enters branches on it rather than adding a zero — `x + 0.0` and
    /// `x` are the same number, but `m/(r − 0.0)` and `m·(1/r)` need not be. See
    /// [`grow_film`] and `docs/plans/phase-10-sei.md`.
    #[serde(default)]
    pub film_thickness_m: Option<f64>,
    /// Lithium \[mol\] deposited as metal on the negative because its particle was full, and
    /// not yet stripped back — the charge-side sibling of [`Self::soc_deficit`]
    /// (`docs/plans/phase-13-past-full.md`). Stored charge: [`soc`] counts it as lithium in
    /// the negative, a discharge strips it before it reaches the particle, and at rest the
    /// particle takes it back as fast as its surface allows. Exactly `0.0` on every cell never
    /// charged past its negative's edge.
    #[serde(default)]
    pub metal_mol: f64,
    /// Electrolyte oxidised at the positive since the cell was built, in moles of the
    /// lithium-equivalent cation it released \[mol\]. A counter: the oxidation's cation is
    /// counted with lithium (it arrives at the negative), so the cell's lithium book closes as
    /// negative + positive + metal − this.
    #[serde(default)]
    pub oxidised_mol: f64,
    /// The share of [`Self::i_last`] \[A, discharge-positive\] the deposition carried: negative
    /// while metal deposited, positive while it stripped. **State**, for the reason
    /// [`Self::i_reversal_last`] is. Exactly `0.0` on every cell never charged past full.
    #[serde(default)]
    pub i_deposit_last: f64,
    /// The share of [`Self::i_last`] \[A, discharge-positive, `<= 0`\] the electrolyte's
    /// oxidation carried. State, as [`Self::i_deposit_last`] is.
    #[serde(default)]
    pub i_oxidise_last: f64,
}

impl SpmState {
    /// A fresh cell at `soc`, its particles uniform at the concentration that
    /// state of charge implies.
    ///
    /// Uniform because a cell that has never carried current has no gradient — the
    /// same statement `EcmState`'s zeroed `v_rc` makes. The two stoichiometries run
    /// in *opposite* directions with SOC (see [`ElectrodeParams::stoich_min`]).
    pub(crate) fn new(spm: &SpmParams, shells: usize, soc: f64, temp_k: f64) -> Self {
        let x = spm.negative.stoich_min + soc * (spm.negative.stoich_max - spm.negative.stoich_min);
        let y = spm.positive.stoich_max - soc * (spm.positive.stoich_max - spm.positive.stoich_min);
        Self {
            c_neg: vec![x * spm.negative.c_max_mol_per_m3; shells],
            c_pos: vec![y * spm.positive.c_max_mol_per_m3; shells],
            temp_k,
            i_last: 0.0,
            soc_deficit: 0.0,
            i_reversal_last: 0.0,
            film_thickness_m: None,
            metal_mol: 0.0,
            oxidised_mol: 0.0,
            i_deposit_last: 0.0,
            i_oxidise_last: 0.0,
        }
    }
}

/// One electrode's derived geometry: what the chemistry stores as physical
/// dimensions, in the form the step actually uses.
///
/// Recomputed per call rather than stored. It is four multiplies from numbers that
/// are already in the chemistry, and caching it would put derived state inside the
/// snapshot — the hazard [`crate::pack`]'s `SourceCache` had to be reasoned about
/// carefully and the one `diffsol` failed on.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Geometry {
    /// Total interfacial area \[m²\] the reaction current spreads over:
    /// `3·ε_s·A·L / R_p`, i.e. the surface area of every particle in the coating.
    pub(crate) area_m2: f64,
    /// Active-material volume \[m³\]: `ε_s·A·L`.
    pub(crate) volume_m3: f64,
}

impl Geometry {
    pub(crate) fn of(spm: &SpmParams, e: &ElectrodeParams) -> Self {
        let volume_m3 = e.active_volume_fraction * spm.electrode_area_m2 * e.thickness_m;
        Self {
            area_m2: 3.0 * volume_m3 / e.particle_radius_m,
            volume_m3,
        }
    }
}

/// The charge this electrode's geometry holds between its stoichiometry limits
/// \[Ah\], from first principles: `Δx · c_max · V_active · F`.
///
/// This is the *geometric* capacity, and it is what [`Working::kappa`] measures the
/// configured capacity against.
#[must_use]
pub(crate) fn geometric_capacity_ah(e: &ElectrodeParams, g: Geometry) -> f64 {
    (e.stoich_max - e.stoich_min) * e.c_max_mol_per_m3 * g.volume_m3 * FARADAY_C_PER_MOL / 3600.0
}

/// Arrhenius correction `exp(Ea/R · (1/T_ref − 1/T))`, the form the parameter sets
/// publish. `1.0` exactly at `T = T_ref`, and exactly `1.0` for `Ea = 0` without
/// evaluating an exponential — which is the shipped chemistry's diffusivity, whose
/// activation energy Chen2020 does not publish.
#[must_use]
fn arrhenius(ea_j_per_mol: f64, t_ref_k: f64, temp_k: f64) -> f64 {
    if ea_j_per_mol == 0.0 {
        return 1.0;
    }
    math::exp(ea_j_per_mol / GAS_CONSTANT_J_PER_MOL_K * (1.0 / t_ref_k - 1.0 / temp_k))
}

/// One electrode, resolved at this cell's temperature and health.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Side<'a> {
    pub(crate) p: &'a ElectrodeParams,
    pub(crate) g: Geometry,
    /// Solid diffusivity \[m²/s\] at the cell's temperature.
    pub(crate) d_s: f64,
    /// Exchange-current amplitude at the cell's temperature, **after** the
    /// resistance-growth division (see [`Working::new`]).
    pub(crate) m_ref: f64,
}

/// Everything a step needs that is derived from the chemistry and the cell's scale
/// factors rather than stored. Built per call; see [`Geometry`] for why.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Working<'a> {
    pub(crate) spm: &'a SpmParams,
    pub(crate) neg: Side<'a>,
    pub(crate) pos: Side<'a>,
    /// Charge-to-stoichiometry scale: geometric capacity ÷ effective capacity.
    ///
    /// # Where the two capacity multipliers land, and why here
    /// The pack composes `capacity_ah × capacity_factor × soh_capacity` and hands
    /// over the product; this factor is the *only* place it enters the model. A
    /// cell configured at exactly its geometric capacity has `κ = 1` and the
    /// physics is untouched — which is true of the shipped chemistry to within its
    /// own rounding, because `capacity_ah` there was derived from this geometry.
    ///
    /// Reading `κ` as "the current the particles actually see" is the honest
    /// picture: a cell holding 10 % fewer amp-hours than its geometry says has 10 %
    /// less active material, so the same terminal current is a 10 % larger flux at
    /// each particle surface. Manufacturing scatter, `Fault::WeakCell` and aging's
    /// `soh_capacity` all arrive here, so an SPM pack shows the same weak-cell
    /// physics a Phase 1 ECM pack does rather than silently ignoring the factors.
    ///
    /// # What it deliberately does not scale
    /// Not the interfacial area, and therefore not the Butler–Volmer current
    /// density: those stay geometric. A literal loss-of-active-material would
    /// shrink both, but then `soh_capacity` would inflate the linearized
    /// charge-transfer resistance too and `soh_resistance` would stop being
    /// *exactly* the factor [`crate::Telemetry::soh_resistance`] says it is. So
    /// this models LAM's inventory effect only; the whole resistance effect is
    /// carried by `soh_resistance` below. That, and the absence of electrode
    /// slippage, are the two honest costs of aging-as-a-multiplier.
    ///
    /// Derived from the **negative** electrode, which is also the one
    /// [`soc`] reads, so amp-hours between the limits come out as the configured
    /// effective capacity exactly. The positive electrode is scaled by the same
    /// factor and traverses its own window at whatever rate its own geometry gives
    /// — for a self-consistent parameter set that is the same number (Chen2020's
    /// two electrodes agree to 3e-5 relative).
    pub(crate) kappa: f64,
    /// Lumped ohmic resistance \[ohms\] after the resistance-growth multiplier.
    pub(crate) r_contact: f64,
    /// The cell's effective capacity \[Ah\] — what [`SpmState::soc_deficit`] is a
    /// fraction of.
    pub(crate) capacity_ah: f64,
    /// Cell temperature \[K\].
    pub(crate) temp_k: f64,
}

impl<'a> Working<'a> {
    /// Resolve the chemistry against one cell's temperature and scale factors.
    ///
    /// `eff_r0_factor` is the product the pack composes — static manufacturing
    /// scatter × aging's `soh_resistance` — and it lands in **two** places:
    ///
    /// * multiplying [`SpmParams::contact_resistance_ohm`], the obvious one; and
    /// * **dividing `m_ref`, and therefore `i_0`, on both electrodes.**
    ///
    /// The second is not polish. The shipped SPM chemistry has
    /// `contact_resistance_ohm = 0` (Chen2020's own value, not an omission), so the
    /// obvious implementation alone would fade capacity with *exactly zero*
    /// resistance growth — the one thing `CLAUDE.md` forbids outright — on the only
    /// SPM chemistry that ships. Dividing `i_0` needs no new constant, and it is
    /// exact rather than approximate: the linearized charge-transfer resistance
    /// `R_ct = R·T/(F·i_0·A)` is inversely proportional to `i_0`, so dividing `i_0`
    /// by the factor multiplies `R_ct` by it. Doing it on **both** electrodes
    /// rather than only the negative (the physical SEI story) is what makes that
    /// identity hold for the cell rather than for half of it.
    pub(crate) fn new(
        spm: &'a SpmParams,
        temp_k: f64,
        eff_r0_factor: f64,
        eff_capacity_ah: f64,
    ) -> Working<'a> {
        let side = |p: &'a ElectrodeParams| {
            let g = Geometry::of(spm, p);
            Side {
                p,
                g,
                d_s: p.diffusivity_m2_per_s
                    * arrhenius(p.diffusivity_ea_j_per_mol, spm.t_ref_k, temp_k),
                m_ref: p.m_ref * arrhenius(p.reaction_ea_j_per_mol, spm.t_ref_k, temp_k)
                    / eff_r0_factor,
            }
        };
        let neg = side(&spm.negative);
        Working {
            spm,
            kappa: geometric_capacity_ah(&spm.negative, neg.g) / eff_capacity_ah,
            neg,
            pos: side(&spm.positive),
            r_contact: spm.contact_resistance_ohm * eff_r0_factor,
            capacity_ah: eff_capacity_ah,
            temp_k,
        }
    }

    /// Molar flux \[mol/(m²·s)\] leaving the **negative** particle's surface at cell
    /// current `i`. Positive on discharge: lithium leaves the negative electrode.
    pub(crate) fn j_neg(&self, i: f64) -> f64 {
        self.kappa * i / (self.neg.g.area_m2 * FARADAY_C_PER_MOL)
    }

    /// Molar flux \[mol/(m²·s)\] leaving the **positive** particle's surface.
    /// Negative on discharge: the positive electrode is being filled.
    pub(crate) fn j_pos(&self, i: f64) -> f64 {
        -self.kappa * i / (self.pos.g.area_m2 * FARADAY_C_PER_MOL)
    }
}

/// [`Working::new`] for this cell's own state: the chemistry at its temperature, with the
/// SEI film's resistance added in series when it has one. Every read of this cell's
/// terminal voltage builds its `Working` here, so the film reaches the solve, the probe and
/// the report alike.
///
/// The film's resistance joins the lumped one **outside** the handed resistance multiplier:
/// it is a resistance in ohms that the film's own growth set, not a factor on the
/// chemistry's. With no film the `Working` is [`Working::new`]'s, untouched.
fn working_at<'a>(
    s: &SpmState,
    spm: &'a SpmParams,
    eff_r0_factor: f64,
    eff_capacity_ah: f64,
) -> Working<'a> {
    let mut w = Working::new(spm, s.temp_k, eff_r0_factor, eff_capacity_ah);
    if let Some(r) = film_resistance_ohm(s, spm) {
        w.r_contact += r;
    }
    w
}

/// The resistance \[ohms\] the SEI film has added by growing, `ρ·(L − L0)/A_neg`, or `None`
/// on a cell with no film.
///
/// Growth only, not the whole film: `ρ` was fitted to the cells' resistance **rise**
/// (`docs/plans/phase-10-slice-a-fit.md`), and the fresh cell's resistance is already the
/// parameter set's. `A_neg` is the negative's whole interfacial area, the area the current
/// crosses the film through.
#[must_use]
pub(crate) fn film_resistance_ohm(s: &SpmState, spm: &SpmParams) -> Option<f64> {
    let (l, sei) = (s.film_thickness_m?, spm.sei.as_ref()?);
    let area = Geometry::of(spm, &spm.negative).area_m2;
    Some(sei.resistivity_ohm_m * (l - sei.initial_thickness_m) / area)
}

/// How far the film has moved the negative's **full** down, as a stoichiometry: the lithium
/// it took, `Z·(L − L0)·A_neg/V̄` moles, over the negative's `c_max·V_active`. `None` on a
/// cell with no film.
///
/// The film takes cyclable lithium, so the positive reaches its own full while the negative
/// is still `δx` short of its old one: the cell's usable window on the negative is
/// `[stoich_min, stoich_max − δx]`. Empty does not move — the negative still empties at
/// `stoich_min`. Closed form in `L` alone, since `A_neg/V_active = 3/R_p`.
#[must_use]
pub(crate) fn film_shift(s: &SpmState, spm: &SpmParams) -> Option<f64> {
    let (l, sei) = (s.film_thickness_m?, spm.sei.as_ref()?);
    let e = &spm.negative;
    Some(
        3.0 * sei.li_per_sei * (l - sei.initial_thickness_m)
            / (sei.partial_molar_volume_m3_per_mol * e.c_max_mol_per_m3 * e.particle_radius_m),
    )
}

/// The lithium \[mol\] the SEI film has taken from the negative since the cell was built,
/// `Z·(L − L0)·A_neg/V̄`, or `None` on a cell with no film.
#[must_use]
pub(crate) fn film_lithium_mol(s: &SpmState, spm: &SpmParams) -> Option<f64> {
    let (l, sei) = (s.film_thickness_m?, spm.sei.as_ref()?);
    let area = Geometry::of(spm, &spm.negative).area_m2;
    Some(
        sei.li_per_sei * (l - sei.initial_thickness_m) * area / sei.partial_molar_volume_m3_per_mol,
    )
}

/// Where a negative stoichiometry sits on the usable window **this cell** has today: the
/// chemistry's, shortened at the top by the film's [`film_shift`]. Exactly
/// [`window_fraction_neg`] on a cell with no film. Unclamped, for the reason that one is.
#[must_use]
fn cell_window_fraction_neg(s: &SpmState, spm: &SpmParams, stoich: f64) -> f64 {
    let e = &spm.negative;
    match film_shift(s, spm) {
        Some(dx) => (stoich - e.stoich_min) / (e.stoich_max - dx - e.stoich_min),
        None => window_fraction_neg(stoich, e),
    }
}

/// The share of the fresh cell's capacity this cell's electrodes still hold, `1 − δx/Δx` —
/// what a slow discharge between its limits delivers, over what it delivered new — or
/// `None` on a cell with no film. The pack multiplies it onto the handed capacity multiplier
/// to report the cell's health.
#[must_use]
pub(crate) fn film_capacity_fraction(s: &SpmState, spm: &SpmParams) -> Option<f64> {
    let e = &spm.negative;
    film_shift(s, spm).map(|dx| 1.0 - dx / (e.stoich_max - e.stoich_min))
}

/// Grow the SEI film over one aging tick of `dt_age` seconds and take the lithium it
/// consumes out of the negative particle. Returns `(q, u_n)`: that lithium's
/// charge-equivalent \[C\], and the graphite's potential against lithium \[V\] it left at.
/// `(0, 0)` on a cell with no film.
///
/// # The law, and the closed form
/// PyBaMM's interstitial-diffusion limited growth, `L·dL/dt = k·e` with
/// `k = V̄·D_li·c_li0·arrhenius/Z` and `e = exp(−F·Δφ/(R·T))`. Frozen over the tick — the
/// potential and the temperature are this cell's at the tick — it integrates exactly to
/// `L'² = L² + 2·k·e·dt`, and the increment is written **rationalised**,
/// `δL = 2·k·e·dt / (√(L² + 2·k·e·dt) + L)`, which subtracts no two nearly-equal numbers:
/// at a 10 s tick the growth is ten orders of magnitude below `L`, and the difference
/// `√(L² + …) − L` would be rounding. [`crate::aging::calendar_increment`] is the precedent.
///
/// `Δφ` is the negative's potential against lithium, `U_n(surface) + η_n`, at the current
/// this cell last carried — PyBaMM's — which at rest is the bulk value the fit used.
///
/// # Where the lithium comes from
/// Every shell of the negative particle loses the same concentration, so a resting particle
/// stays uniform. The film draws on the surface, but diffusion across the particle is many
/// orders of magnitude faster than the film grows, so the gradient that would leave relaxes
/// within the tick.
///
/// # Why the charge is in the engine's units
/// `q` is what moving that lithium through the terminals would have counted, `δn·F/κ`
/// (see [`Working::kappa`]). Every other charge in the cell's energy ledger is counted that
/// way, so the film's share closes the ledger on a scattered or cycle-aged cell as well as
/// on a nominal one, where `κ = 1` and it is plain `δn·F`.
pub(crate) fn grow_film(
    s: &mut SpmState,
    spm: &SpmParams,
    eff_r0_factor: f64,
    eff_capacity_ah: f64,
    dt_age: f64,
) -> (f64, f64) {
    let (Some(l), Some(sei)) = (s.film_thickness_m, spm.sei.as_ref()) else {
        return (0.0, 0.0);
    };
    let temp_k = s.temp_k;
    // `step` may not panic, and a cell outside the physical domain is not rewarded with an
    // infinite rate: the guard `aging::calendar_rate` takes.
    let domain = dt_age > 0.0 && temp_k > 0.0 && temp_k.is_finite();
    if !domain {
        return (0.0, 0.0);
    }
    let w = working_at(s, spm, eff_r0_factor, eff_capacity_ah);
    let neg = &w.neg;
    let c_max = neg.p.c_max_mol_per_m3;
    let i = s.i_last;
    let div = stored_division(s, i);
    let dphi = if div.metal {
        // Past full the negative's potential is the metal's (see [`negative_potential`]).
        negative_potential(
            &w,
            s.c_neg[s.c_neg.len() - 1],
            s.c_neg.len(),
            &div,
            i - div.i_p,
        )
    } else {
        let c_s = clamp_surface(
            c_surface(
                &s.c_neg,
                neg.p.particle_radius_m,
                neg.d_s,
                w.j_neg(stored_split(s, i)),
            ),
            c_max,
        );
        ocp_at(neg.p, c_s / c_max, temp_k, spm.t_ref_k)
            + overpotential(neg, temp_k, spm.c_e_mol_per_m3, c_s, i / neg.g.area_m2)
    };
    let dl = film_growth_m(sei, spm.t_ref_k, temp_k, l, dphi, dt_age);
    s.film_thickness_m = Some(l + dl);
    let moles = sei.li_per_sei * dl * neg.g.area_m2 / sei.partial_molar_volume_m3_per_mol;
    let dc = moles / neg.g.volume_m3;
    for c in &mut s.c_neg {
        *c -= dc;
    }
    // Booked at the bulk's potential after the tick, the stoichiometry the per-electrode
    // stored energy is read at.
    let x = mean_concentration(&s.c_neg) / c_max;
    (
        moles * FARADAY_C_PER_MOL / w.kappa,
        energy_potential(neg.p, x, spm.t_ref_k),
    )
}

/// How much a film `l` thick \[m\] grows \[m\] over `dt_age` seconds at the potential `dphi`
/// \[V, against lithium\] and temperature `temp_k`, in [`grow_film`]'s rationalised closed
/// form. Shared with [`crate::dfn`]'s film, which calls it once per negative node, so the
/// two models grow the same law with the same arithmetic.
#[must_use]
pub(crate) fn film_growth_m(
    sei: &SeiParams,
    t_ref_k: f64,
    temp_k: f64,
    l: f64,
    dphi: f64,
    dt_age: f64,
) -> f64 {
    let k = sei.partial_molar_volume_m3_per_mol * sei.d_li_m2_per_s * sei.c_li0_mol_per_m3
        / sei.li_per_sei
        * arrhenius(sei.growth_ea_j_per_mol, t_ref_k, temp_k);
    let e = math::exp(-FARADAY_C_PER_MOL * dphi / (GAS_CONSTANT_J_PER_MOL_K * temp_k));
    let two_ke_dt = 2.0 * k * e * dt_age;
    two_ke_dt / ((l * l + two_ke_dt).sqrt() + l)
}

/// Open-circuit potential \[V\] of one electrode against lithium metal, by clamped
/// linear interpolation over its stoichiometry.
///
/// The table runs **downhill** — see [`OcpTable`] — so this is decreasing in
/// `stoich`. Clamping at the ends is why the shipped tables carry a margin past the
/// usable window: a particle's *surface* stoichiometry runs outside its bulk limits
/// under load, and a table that stopped at the limits would report a flat OCP
/// exactly where the physics is steepest.
#[must_use]
pub fn ocp_lookup(table: &OcpTable, stoich: f64) -> f64 {
    interp1(&table.stoich, &table.volts, stoich)
}

/// `∂U/∂stoich` \[V\] of [`ocp_lookup`]: the slope of the segment the lookup lands in.
///
/// Piecewise **constant**, because the lookup is piecewise linear — and exactly `0` past
/// either end, because the lookup clamps there. Both facts matter to whoever differentiates
/// a cell voltage: the derivative is discontinuous at every breakpoint and a difference
/// quotient straddling one measures neither adjacent segment.
///
/// Written against the same bracket [`ocp_lookup`] uses, so the two never disagree about
/// which segment a stoichiometry is in — including at a clamped end, where the bracket
/// answers `lo == hi` and this answers zero.
#[must_use]
pub fn ocp_slope(table: &OcpTable, stoich: f64) -> f64 {
    crate::ecm::interp1_slope(&table.stoich, &table.volts, stoich)
}

/// One electrode's entropy coefficient `∂U/∂T` \[V/K\] at `stoich`: its
/// `[spm.*.entropic]` table where the chemistry gives one (clamped linear interpolation),
/// else its scalar `docp_dt_v_per_k` — which is `0` on every chemistry shipped before
/// Phase 11, and must be `0` beside a table.
#[must_use]
pub(crate) fn entropic_v_per_k(e: &ElectrodeParams, stoich: f64) -> f64 {
    match &e.entropic {
        Some(t) => interp1(&t.stoich, &t.v_per_k, stoich),
        None => e.docp_dt_v_per_k,
    }
}

/// The mean of [`entropic_v_per_k`] \[V/K\] over the stoichiometry path `a → b` — exact for
/// the piecewise-linear table (its antiderivative, clamped flat past either end, as the
/// lookup is), and the scalar itself for an electrode with no table.
///
/// Why it exists: under a step's constant current a particle's bulk stoichiometry moves in
/// a straight line, so the reversible heat's step mean is `−I·T` times this — exact at any
/// step length. The two-point rules the heat corrections use for the irreversible part
/// cannot follow it: the coefficient changes with the charge passed, and on the LG M50 it
/// changes sign across the window (Phase 11 slice C measured an hour-long `Spm` step at
/// 0.54 K against 0.81 K in one-minute steps with the endpoint rule).
#[must_use]
pub(crate) fn entropic_mean(e: &ElectrodeParams, a: f64, b: f64) -> f64 {
    let Some(t) = &e.entropic else {
        return e.docp_dt_v_per_k;
    };
    crate::ecm::interp1_mean(&t.stoich, &t.v_per_k, a, b)
}

/// The cell's reversible heat as a step MEAN \[W\]: `−T·i_p·c̄`, with `c̄` the cell
/// coefficient's exact mean over the bulk path from `(x0, y0)` to `(x1, y1)` that a step at
/// the particles' current `i_p` traces. Exactly `0.0`-valued arithmetic on electrodes with
/// no coefficient (the scalars' difference, both zero on every shipped file but one).
#[must_use]
pub(crate) fn entropic_mean_w(
    neg: &ElectrodeParams,
    pos: &ElectrodeParams,
    temp_k: f64,
    i_p: f64,
    (x0, x1): (f64, f64),
    (y0, y1): (f64, f64),
) -> f64 {
    let c = entropic_mean(pos, y0, y1) - entropic_mean(neg, x0, x1);
    -temp_k * i_p * c
}

/// Whether this electrode's potential moves with temperature at all. `false` for an
/// electrode with no table and a zero scalar, which is what keeps [`ocp_at`] and its
/// siblings on the exact arithmetic they had before Phase 11 for every shipped chemistry
/// but the one that opts in.
pub(crate) fn has_entropic(e: &ElectrodeParams) -> bool {
    e.entropic.is_some() || e.docp_dt_v_per_k != 0.0
}

/// One electrode's open-circuit potential \[V\] at `stoich` and **temperature**:
/// `U(stoich) + (temp_k − t_ref_k)·∂U/∂T(stoich)`, PyBaMM's form, with the table read as
/// the potential at `t_ref_k` (`docs/plans/phase-11-fitting.md`, decision 3).
///
/// Exactly [`ocp_lookup`] on an electrode with no entropy coefficient — a branch, not an
/// added zero.
#[must_use]
pub(crate) fn ocp_at(e: &ElectrodeParams, stoich: f64, temp_k: f64, t_ref_k: f64) -> f64 {
    let u = ocp_lookup(&e.ocp, stoich);
    if has_entropic(e) {
        u + (temp_k - t_ref_k) * entropic_v_per_k(e, stoich)
    } else {
        u
    }
}

/// `∂/∂stoich` of [`ocp_at`] \[V\]: the table's segment slope, plus the temperature
/// shift's own slope on an electrode with an entropic table (a scalar's is zero).
#[must_use]
pub(crate) fn ocp_at_slope(e: &ElectrodeParams, stoich: f64, temp_k: f64, t_ref_k: f64) -> f64 {
    let s = ocp_slope(&e.ocp, stoich);
    match &e.entropic {
        Some(t) => {
            s + (temp_k - t_ref_k) * crate::ecm::interp1_slope(&t.stoich, &t.v_per_k, stoich)
        }
        None => s,
    }
}

/// The potential \[V\] one electrode's **stored energy** is counted at:
/// `U(stoich) − t_ref_k·∂U/∂T(stoich)`, which is `U(stoich, T) − T·∂U/∂T` at any `T`.
///
/// Why not [`ocp_at`]: with an entropy coefficient the heat is `I·(U − V) − I·T·∂U/∂T`,
/// so electrical work plus heat is `I·(U − T·∂U/∂T)`, and an energy ledger closes against
/// that potential, not against `U`. It does not depend on the temperature, which is what
/// lets a lithium inventory carry one stored energy whatever the cell's temperature does.
/// Exactly [`ocp_lookup`] with no coefficient.
#[must_use]
pub(crate) fn energy_potential(e: &ElectrodeParams, stoich: f64, t_ref_k: f64) -> f64 {
    let u = ocp_lookup(&e.ocp, stoich);
    if has_entropic(e) {
        u - t_ref_k * entropic_v_per_k(e, stoich)
    } else {
        u
    }
}

/// Volume-weighted mean concentration \[mol/m³\] of a particle's shells.
///
/// The finite-volume weights are the shell volumes `(r_hi³ − r_lo³)/3` with the
/// `4π` cancelled; this is the quantity the scheme conserves, so it is the one that
/// maps onto lithium inventory.
#[must_use]
pub fn mean_concentration(c: &[f64]) -> f64 {
    let mut num = 0.0;
    let mut den = 0.0;
    for (i, &ci) in c.iter().enumerate() {
        let r_lo = i as f64;
        let r_hi = (i + 1) as f64;
        // dr³ is a common factor of every weight, so it cancels and the shell
        // index does the work directly.
        let vol = r_hi * r_hi * r_hi - r_lo * r_lo * r_lo;
        num += ci * vol;
        den += vol;
    }
    num / den
}

/// Surface concentration \[mol/m³\], extrapolated a half-shell out from the
/// outermost shell average along the gradient the flux boundary condition imposes.
///
/// `j_surf` is the flux \[mol/(m²·s)\] *leaving* the surface, so a discharging
/// negative particle (positive flux) reads a surface **below** its outermost shell
/// average. That gap is the concentration overpotential, and it is what makes a
/// hard discharge end early — the surface hits the cut-off while the bulk still
/// holds lithium.
#[must_use]
pub fn c_surface(c: &[f64], r_p: f64, d_s: f64, j_surf: f64) -> f64 {
    surface_from_outer(c[c.len() - 1], c.len(), r_p, d_s, j_surf)
}

/// [`c_surface`] from the outer shell's value and the shell count alone — the only two
/// things it reads off the profile. [`probe_at`] needs it for an *end-of-step* outer
/// shell that exists as a number, not as a profile.
#[must_use]
pub(crate) fn surface_from_outer(
    c_outer: f64,
    shells: usize,
    r_p: f64,
    d_s: f64,
    j_surf: f64,
) -> f64 {
    let dr = r_p / shells as f64;
    c_outer - 0.5 * dr * j_surf / d_s
}

/// Clamp a surface concentration into the open interval the kinetics are defined
/// on, as a fraction of `c_max`.
///
/// `i_0 ∝ √(c_s·(c_max − c_s))` is real only inside `(0, c_max)`, and an
/// overdriven cell can put a *surface* concentration outside it for a step. The
/// state itself is never clamped — since `docs/plans/porous-reversal.md` and Phase 13 the
/// particles stop at their edges instead ([`split`], [`divide`]), carrying no more than
/// takes a surface here — so this guard is confined to the lookups, which is what keeps
/// `step` free of NaNs without quietly rewriting the physics.
#[must_use]
pub(crate) fn clamp_surface(c_s: f64, c_max: f64) -> f64 {
    c_s.clamp(SURFACE_EDGE * c_max, (1.0 - SURFACE_EDGE) * c_max)
}

/// How close to empty or full, as a fraction of `c_max`, a surface concentration may sit
/// before [`clamp_surface`] holds it there. Not physics: `i_0 ∝ √(c_s·(c_max − c_s))` is
/// real only strictly inside `(0, c_max)`, and this is the margin that keeps it so.
/// [`current_window`] reads the same number, so the range it declares is exactly the range
/// over which no clamp is acting.
pub(crate) const SURFACE_EDGE: f64 = 1.0e-6;

/// Butler–Volmer overpotential \[V\] driving current density `i_s` \[A/m²\] at an
/// electrode whose surface sits at `c_s`.
///
/// # The closed form, and where it is exact
/// Butler–Volmer is
/// `i_s = i_0·[exp(αFη/RT) − exp(−(1−α)Fη/RT)]`, which inverts in closed form only
/// for **symmetric kinetics** (`α = 0.5`), where it collapses to
/// `η = (R·T/(α·F))·asinh(i_s/(2·i_0))`. Both electrodes of every parameter set
/// shipped here are symmetric, so this is exact for them. For an asymmetric set the
/// expression above is evaluated with that electrode's own `α` and is an
/// approximation — stated here rather than hidden, and preferable to refusing to
/// load such a set or to paying a per-electrode Newton solve inside every voltage
/// evaluation.
#[must_use]
pub(crate) fn overpotential(side: &Side<'_>, temp_k: f64, c_e: f64, c_s: f64, i_s: f64) -> f64 {
    let c_max = side.p.c_max_mol_per_m3;
    let i_0 = side.m_ref * (c_e * c_s * (c_max - c_s)).sqrt();
    let prefactor =
        GAS_CONSTANT_J_PER_MOL_K * temp_k / (side.p.charge_transfer_alpha * FARADAY_C_PER_MOL);
    prefactor * math::asinh(i_s / (2.0 * i_0))
}

/// One electrode's contribution to the terminal voltage \[V\]: its open-circuit
/// potential at the **surface** stoichiometry plus its Butler–Volmer overpotential.
///
/// `j_surf` is the flux leaving that particle and `i_s` the current density driving
/// its reaction; both carry the electrode's own sign, so the caller passes the
/// signed pair and this function needs no notion of which electrode it is.
#[must_use]
///
/// `c_outer` and `shells` are the outermost shell's concentration \[mol/m³\] and the
/// profile's shell count — all [`c_surface`] reads — so the caller decides *which* outer
/// shell: the stored one, or the end-of-step one [`probe_at`] solves for.
pub(crate) fn half(
    w: &Working<'_>,
    c_outer: f64,
    shells: usize,
    side: &Side<'_>,
    j_surf: f64,
    i_s: f64,
) -> f64 {
    let c_s = clamp_surface(
        surface_from_outer(c_outer, shells, side.p.particle_radius_m, side.d_s, j_surf),
        side.p.c_max_mol_per_m3,
    );
    ocp_at(
        side.p,
        c_s / side.p.c_max_mol_per_m3,
        w.temp_k,
        w.spm.t_ref_k,
    ) + overpotential(side, w.temp_k, w.spm.c_e_mol_per_m3, c_s, i_s)
}

/// The kinetic part of the terminal voltage \[V\] at cell current `i` \[A,
/// discharge-positive\] for a cell at the chemistry's declared **empty**: both electrodes'
/// Butler–Volmer overpotentials for a reaction spread evenly over their whole interfacial
/// area, at the surface stoichiometries the chemistry calls empty and at its reference
/// electrolyte concentration. Negative on discharge, and falling as `i` rises.
///
/// What a cell past its edge pays for current its particles no longer carry: the reversal
/// crosses the same interfaces, so it is charged their kinetics. Read at the declared empty
/// rather than at the cell's actual surface, so it depends on no clamp margin and no step
/// length — the property [`crate::dfn`]'s continuation past its edge needs, which a solve's
/// tangent over a step does not have. See `docs/plans/porous-reversal.md`.
#[must_use]
pub(crate) fn kinetics_at_empty_v(
    spm: &SpmParams,
    temp_k: f64,
    eff_r0_factor: f64,
    eff_capacity_ah: f64,
    i: f64,
) -> f64 {
    let w = Working::new(spm, temp_k, eff_r0_factor, eff_capacity_ah);
    let c_n = w.neg.p.stoich_min * w.neg.p.c_max_mol_per_m3;
    let c_p = w.pos.p.stoich_max * w.pos.p.c_max_mol_per_m3;
    let c_e = spm.c_e_mol_per_m3;
    overpotential(&w.pos, temp_k, c_e, c_p, -i / w.pos.g.area_m2)
        - overpotential(&w.neg, temp_k, c_e, c_n, i / w.neg.g.area_m2)
}

/// Whether both particle surfaces lie inside `[0, c_max]`, read the way [`voltage`] reads
/// them: from the outermost shell along the flux of the particles' current `i_p`. See
/// [`EventFlags::SURFACE_OUT_OF_RANGE`].
///
/// The physical bounds and **not** [`clamp_surface`]'s band, on measurement: past empty this
/// model parks a surface on that band's edge by construction ([`split`]), and rounding lands
/// it a hair outside — up to 2.4e-18 of `c_max` below the empty edge and 1e-16 above the
/// full one, on 494 steps of 2–5 C discharges driven past empty. A band test flagged every one
/// of them as a surface past full or empty.
///
/// Each particle at its own current since Phase 13 ([`Division`]); the one current `i_p`
/// everywhere inside the window.
#[must_use]
fn surfaces_in_range(w: &Working<'_>, s: &SpmState, div: &Division) -> bool {
    let in_band = |c: &[f64], side: &Side<'_>, j_surf: f64| {
        let c_max = side.p.c_max_mol_per_m3;
        let c_s = surface_from_outer(
            c[c.len() - 1],
            c.len(),
            side.p.particle_radius_m,
            side.d_s,
            j_surf,
        );
        (0.0..=c_max).contains(&c_s)
    };
    in_band(&s.c_neg, &w.neg, w.j_neg(div.i_n)) && in_band(&s.c_pos, &w.pos, w.j_pos(div.i_pp))
}

/// Terminal voltage \[V\] at cell current `i` \[A, discharge-positive\], evaluated
/// from the **start-of-step** solid state.
///
/// `V = (U_p + η_p) − (U_n + η_n) − i·R_contact`. Nonlinear in `i` through both
/// overpotentials *and* through both surface concentrations, which the flux
/// boundary condition shifts — this is what ends the pack's closed-form solve.
#[must_use]
fn voltage(w: &Working<'_>, s: &SpmState, i_p: f64, i: f64) -> f64 {
    let outer = |c: &[f64]| (c[c.len() - 1], c.len());
    voltage_split(w, outer(&s.c_neg), outer(&s.c_pos), i_p, i)
}

/// Terminal voltage \[V\] given each particle's outermost shell `(concentration, shell
/// count)`: the surface is extrapolated from that shell along the flux of the current the
/// **particles** carry, `i_p`, and the kinetics and contact resistance carry the **cell's**
/// current `i`. The two are the same current everywhere except past empty, where the
/// particles carry only what takes their bulk to empty and the rest is carried by the
/// reversal (see [`split`]) — across the same interface, so through the same kinetics.
#[must_use]
fn voltage_split(w: &Working<'_>, neg: (f64, usize), pos: (f64, usize), i_p: f64, i: f64) -> f64 {
    let n = half(w, neg.0, neg.1, &w.neg, w.j_neg(i_p), i / w.neg.g.area_m2);
    let p = half(w, pos.0, pos.1, &w.pos, w.j_pos(i_p), -i / w.pos.g.area_m2);
    p - n - i * w.r_contact
}

/// The cell's equilibrium voltage \[V\] at the chemistry's declared empty: both particles'
/// bulk at `stoich_min` (negative) and `stoich_max` (positive), where [`soc`] reads `0`.
/// The point the reversal ramp starts from — this model's own, not the equivalent
/// circuit's `OCV(0)`.
#[must_use]
pub(crate) fn empty_voltage(w: &Working<'_>) -> f64 {
    ocp_at(w.pos.p, w.pos.p.stoich_max, w.temp_k, w.spm.t_ref_k)
        - ocp_at(w.neg.p, w.neg.p.stoich_min, w.temp_k, w.spm.t_ref_k)
}

/// How far below [`empty_voltage`] the reversal ramp has taken the cell at deficit `d`
/// \[V\]: `v_per_soc · d`, stopping at `floor_v`. Exactly `0.0` at `d <= 0`, so every cell
/// that has never been driven past empty subtracts a literal zero.
#[must_use]
pub(crate) fn reversal_drop(w: &Working<'_>, rev: &ReversalParams, d: f64) -> f64 {
    if d > 0.0 {
        (rev.v_per_soc * d)
            .min(empty_voltage(w) - rev.floor_v)
            .max(0.0)
    } else {
        0.0
    }
}

/// The reversal channel's open-circuit voltage \[V\] at deficit `d`: the ramp down from
/// [`empty_voltage`], stopping at the floor. What a unit of charge moved into (or out of)
/// the deficit is booked at, so the stored energy of the deficit is a function of `d`
/// alone and the ledger closes whatever the particles hold.
#[must_use]
pub(crate) fn reversal_ocv(w: &Working<'_>, rev: &ReversalParams, d: f64) -> f64 {
    empty_voltage(w) - reversal_drop(w, rev, d)
}

/// How a step of `dt > 0` seconds carrying `i` divides between the particles and the
/// reversal: `(i_p, d_end)`, the particles' current \[A\] and the deficit at the end of
/// the step. `edge` is [`discharge_edge`] for this step: the most discharge the particles
/// can carry, whether their surface or their bulk is what runs out.
///
/// * With **no deficit** the particles carry up to `edge` and the rest starts one.
/// * With **a deficit** the particles carry exactly `edge` — all they can give — so what
///   the terminals do not take out repays the deficit: a
///   charge repays it before it reaches the particles (the equivalent circuit's order),
///   and at rest the particle's own lithium repays it as fast as its surface allows.
/// * A step that repays the whole deficit gives the deficit exactly what clears it and
///   the particles the rest, so `d_end` is never below zero.
///
/// Inside the window `i <= edge` and the deficit is zero, so this returns `(i, 0.0)`.
#[must_use]
fn split(w: &Working<'_>, s: &SpmState, edge: f64, i: f64, dt: f64) -> (f64, f64) {
    split_from(w, s.soc_deficit, edge, i, dt)
}

/// [`split`], from the deficit `d0` the step starts at rather than from a whole state: the
/// many-particle cell divides its current the same way and keeps its deficit in a state of
/// its own ([`crate::ensemble`]).
#[must_use]
pub(crate) fn split_from(w: &Working<'_>, d0: f64, edge: f64, i: f64, dt: f64) -> (f64, f64) {
    let per_amp = dt / (3600.0 * w.capacity_ah);
    // With no deficit the particles carry the current up to their edge; with one they
    // carry exactly the edge — all they can — and what the cell does not take out of the
    // terminals repays the deficit.
    // A current that is not discharging cannot drive the cell past empty: at rest on an edge
    // that rounding puts a hair below zero, splitting would book that hair as a deficit.
    if d0 == 0.0 && i <= 0.0 {
        return (i, 0.0);
    }
    let i_p = if d0 > 0.0 { edge } else { i.min(edge) };
    if !i_p.is_finite() {
        return (i, d0);
    }
    let d_end = d0 + (i - i_p) * per_amp;
    if d_end < 0.0 {
        // Repaid within the step: the deficit takes exactly what clears it, the particles
        // the rest.
        (i + d0 / per_amp, 0.0)
    } else {
        (i_p, d_end)
    }
}

/// The most discharge current \[A\] the particles can carry over a step of `dt > 0`: the
/// lower of the current that takes a **surface** to the edge [`clamp_surface`] holds
/// ([`current_window`]'s upper end, unpulled) and the one that takes the **bulk** to the
/// chemistry's empty ([`bulk_window`]'s). Past it the reversal carries the rest.
#[must_use]
fn discharge_edge(w: &Working<'_>, s: &SpmState, ends: (OuterShell, OuterShell), dt: f64) -> f64 {
    let bulk = bulk_window(w, s, dt).1;
    match current_window(w, s, Some(ends)) {
        Some((_, surf)) => surf.min(bulk),
        None => bulk,
    }
}

/// Whether [`split`] reads [`discharge_edge`] at any current up to `i`. It does not on a cell
/// with no deficit that is not discharging, which [`split_from`] answers before it looks.
#[must_use]
fn reads_discharge_edge(s: &SpmState, i: f64) -> bool {
    let idle = s.soc_deficit == 0.0 && i <= 0.0;
    !idle
}

/// The particles' share of `i` on a read where no time passes: what the step that produced
/// this state left the reversal carrying is held, and the particles take the rest. `i`
/// itself on every cell never driven past its edge, bit for bit.
#[must_use]
fn stored_split(s: &SpmState, i: f64) -> f64 {
    i - s.i_reversal_last
}

// --- past full: the two outlets (Phase 13, `docs/plans/phase-13-past-full.md`) -------------

/// How one step's current divides inside the cell, all discharge-positive \[A\]: the
/// particles' share after the reversal ([`split`]), and — past full — each particle's own
/// current once the two outlets have taken theirs. Inside the window both outlets are exactly
/// `0.0` and both particles carry `i_p`, which is the single current every read used before.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Division {
    /// The particles' share of the cell current, after the reversal's.
    pub(crate) i_p: f64,
    /// The negative particle's own current, `i_p − i_dep`.
    pub(crate) i_n: f64,
    /// The positive particle's own current, `i_p − i_ox`.
    pub(crate) i_pp: f64,
    /// Deposition's share: negative while lithium deposits as metal, positive while it strips.
    pub(crate) i_dep: f64,
    /// The electrolyte oxidation's share, `<= 0`.
    pub(crate) i_ox: f64,
    /// Whether the negative's potential is the metal's (see [`negative_potential`]): metal was
    /// held at the step's start, or the step deposited some.
    pub(crate) metal: bool,
    /// The metal \[mol\] the step leaves; what [`advance`] commits.
    pub(crate) metal_end_mol: f64,
}

impl Division {
    /// Inside the window: the one current, no outlet.
    pub(crate) fn plain(i_p: f64, metal_mol: f64) -> Self {
        Self {
            i_p,
            i_n: i_p,
            i_pp: i_p,
            i_dep: 0.0,
            i_ox: 0.0,
            metal: false,
            metal_end_mol: metal_mol,
        }
    }

    /// Whether either outlet is in play, so the reads below leave the old arithmetic.
    pub(crate) fn outlets(&self) -> bool {
        self.metal || self.i_ox != 0.0
    }
}

/// `F/(R·T)` \[1/V\].
pub(crate) fn f_over_rt(temp_k: f64) -> f64 {
    FARADAY_C_PER_MOL / (GAS_CONSTANT_J_PER_MOL_K * temp_k)
}

/// The electrolyte oxidation's current \[A, discharge-positive, `<= 0`\] at a positive
/// potential `phi` \[V against lithium\]: `−A_p·i0·[exp(α·f·η) − 1 − α·f·η]` with
/// `η = phi − U_ox`, and **exactly `0.0`** at and below the onset. The law is Lee 2019's
/// irreversible Tafel form; the `− 1 − α·f·η` is this engine's, so that the current and its
/// slope both start from zero at the onset (`docs/plans/phase-13-past-full.md`).
#[must_use]
pub(crate) fn oxidation_current(w: &Working<'_>, phi: f64) -> f64 {
    let oc = &w.spm.overcharge;
    let eta = phi - oc.oxidation_onset_v;
    if eta.is_nan() || eta <= 0.0 {
        return 0.0;
    }
    let u = oc.oxidation_transfer_coefficient * f_over_rt(w.temp_k) * eta;
    -w.pos.g.area_m2 * oc.oxidation_exchange_a_per_m2 * (math::exp_m1(u) - u)
}

/// The positive's potential \[V against lithium\] at which the oxidation carries `i_ox`
/// \[A, `< 0`\]: [`oxidation_current`] inverted.
///
/// With `c = −i_ox/(A_p·i0)` it solves `expm1(u) − u = c` for `u = α·f·η >= 0`. The left side
/// is convex and rising, so Newton started at or above the root walks down to it without
/// overshooting; the start `min(√(2c), max(1.7, ln 2c))` bounds the root from above (the left
/// side is at least `u²/2` everywhere and at least `e^u/2` past 1.68). It stops when a step no
/// longer moves `u` down — rounding — so the answer is the same bits on every run.
#[must_use]
pub(crate) fn oxidation_potential(w: &Working<'_>, i_ox: f64) -> f64 {
    let oc = &w.spm.overcharge;
    let c = -i_ox / (w.pos.g.area_m2 * oc.oxidation_exchange_a_per_m2);
    let mut u = if c > 0.0 && c.is_finite() {
        (2.0 * c).sqrt().min(math::ln(2.0 * c).max(1.7))
    } else {
        0.0
    };
    for _ in 0..200 {
        let e = math::exp_m1(u);
        if e.is_nan() || e <= 0.0 {
            break;
        }
        let next = u - (e - u - c) / e;
        if next.is_nan() || next >= u {
            break;
        }
        u = next.max(0.0);
    }
    oc.oxidation_onset_v + u / (oc.oxidation_transfer_coefficient * f_over_rt(w.temp_k))
}

/// The deposition law's overpotential \[V\] carrying `i_dep` \[A, discharge-positive:
/// negative deposits, positive strips\] over the negative's interfacial area: Phase 12's
/// `J = F·k·c_e·[exp(−α·f·η) − exp((1 − α)·f·η)]`, `J = −i_dep/A_n` the plating current
/// density, inverted. Zero at zero current, negative while depositing, and strictly falling
/// as more charge deposits.
///
/// No closed form for `α ≠ ½`. The root is bracketed — `z = f·η` lies in
/// `[−ln(1 + c)/α, 0]` for `c = J/(F·k·c_e) > 0` and `[0, ln(1 − c)/(1 − α)]` for `c < 0`,
/// since each exponential alone bounds the difference — and bisected to rounding.
#[must_use]
fn deposition_overpotential(w: &Working<'_>, i_dep: f64) -> f64 {
    let oc = &w.spm.overcharge;
    let a = oc.deposition_transfer_coefficient;
    let i0 = FARADAY_C_PER_MOL * oc.deposition_rate_constant_m_per_s * w.spm.c_e_mol_per_m3;
    let c = -i_dep / (w.neg.g.area_m2 * i0);
    if c == 0.0 || !c.is_finite() {
        return 0.0;
    }
    // Falling in `z`.
    let h = |z: f64| math::exp(-a * z) - math::exp((1.0 - a) * z) - c;
    let (lo, hi) = if c > 0.0 {
        (-math::ln(1.0 + c) / a, 0.0)
    } else {
        (0.0, math::ln(1.0 - c) / (1.0 - a))
    };
    // `h` falls, so `-h` rises: the bisection below wants a rising function.
    bisect_rising(lo, hi, |z| -h(z)) / f_over_rt(w.temp_k)
}

/// The root of a **rising** function `r` on `[lo, hi]` with `r(lo) <= 0 <= r(hi)`, by
/// bisection until the midpoint is one of the ends — rounding. Bisection rather than Newton
/// because the functions it serves run through piecewise-linear tables, where a Newton step
/// can straddle a breakpoint; the cost is paid only past full.
#[must_use]
fn bisect_rising(mut lo: f64, mut hi: f64, r: impl Fn(f64) -> f64) -> f64 {
    for _ in 0..300 {
        let mid = 0.5 * (lo + hi);
        if !(mid > lo && mid < hi) {
            break;
        }
        if r(mid) > 0.0 {
            hi = mid;
        } else {
            lo = mid;
        }
    }
    lo
}

/// One particle's charge edge \[A, discharge-positive\]: the current at which its end-of-step
/// surface `c_s(i) = a − b·g·i` (as in [`current_window`]) reaches `surf`, or its bulk
/// `mean − 3·dt·g·i/r_p` (as in [`bulk_window`]) reaches `bulk`, whichever comes first on a
/// charge. `g` is the particle's flux per ampere. `−∞` where that is not finite.
#[must_use]
pub(crate) fn charge_edge(
    (a, b): (f64, f64),
    mean: f64,
    (surf, bulk): (f64, f64),
    g: f64,
    r_p: f64,
    dt: f64,
) -> f64 {
    let at_surface = (a - surf) / (b * g);
    let at_bulk = (mean - bulk) / (3.0 * dt * g / r_p);
    let e = at_surface.max(at_bulk);
    if e.is_finite() {
        e
    } else {
        f64::NEG_INFINITY
    }
}

/// The most **charge** \[A, discharge-positive, so `<= 0`\] each particle can take over a step
/// of `dt > 0`, `(negative, positive)`: the current that takes the negative's surface to the
/// edge [`clamp_surface`] holds or its bulk to `c_max`, and the positive's surface to its edge
/// or its bulk to empty, whichever comes first on each. The particles' physical limits, not
/// the window's full: the space between the two stays as it was. Past either, that particle
/// carries no more and the rest goes to its outlet.
///
/// `−∞` where the closed form is not finite (no edge to hold to).
#[must_use]
fn charge_edges(
    w: &Working<'_>,
    s: &SpmState,
    ends: (OuterShell, OuterShell),
    dt: f64,
) -> (f64, f64) {
    let edge = |c: &[f64], side: &Side<'_>, o: OuterShell, g: f64, surf: f64, bulk: f64| {
        let r_p = side.p.particle_radius_m;
        let dr = r_p / c.len() as f64;
        charge_edge(
            ((o.t - o.m) / o.d, o.k / o.d + 0.5 * dr / side.d_s),
            mean_concentration(c),
            (surf, bulk),
            g,
            r_p,
            dt,
        )
    };
    let (cn, cp) = (w.neg.p.c_max_mol_per_m3, w.pos.p.c_max_mol_per_m3);
    (
        edge(
            &s.c_neg,
            &w.neg,
            ends.0,
            w.j_neg(1.0),
            (1.0 - SURFACE_EDGE) * cn,
            cn,
        ),
        edge(
            &s.c_pos,
            &w.pos,
            ends.1,
            w.j_pos(1.0),
            SURFACE_EDGE * cp,
            0.0,
        ),
    )
}

/// [`charge_edges`] where [`divide`] reads them — a charging particle current `i_p`, or metal
/// held — and `−∞`, no edge, where it does not.
#[must_use]
fn needed_charge_edges(
    w: &Working<'_>,
    s: &SpmState,
    ends: (OuterShell, OuterShell),
    i_p: f64,
    dt: f64,
) -> (f64, f64) {
    if i_p < 0.0 || s.metal_mol > 0.0 {
        charge_edges(w, s, ends, dt)
    } else {
        (f64::NEG_INFINITY, f64::NEG_INFINITY)
    }
}

/// Divide the particles' share `i_p` \[A\] of a step of `dt > 0` between each particle and its
/// outlet. `rev` is the reversal's share (`i − i_p`), which the kinetics carry too; `p0` the
/// positive's potential at `i_p` read the way the window always read it, which is all this
/// needs where no outlet is in play.
///
/// * **The negative.** With no metal it carries `i_p` down to its edge `e_n`; past it, the
///   rest deposits. With metal held it carries exactly its edge — all the lithium it can take
///   — and the metal makes up the difference, stripping (or depositing more) as the current
///   asks: the mirror of [`split`]'s deficit, which a charge repays first. A step that would
///   strip more than the metal holds strips it all and the particle carries the rest.
/// * **The positive.** Below the onset at `i_p`, nothing. Above it, intercalation and
///   oxidation share the positive's potential: the intercalation current `x` is the root of
///   `x + i_ox(φ(x)) = i_p`, rising in `x` because a smaller charge lowers `φ`. And it may
///   not pass the edge `e_p`: if the root would, intercalation carries `e_p` and the
///   oxidation the rest, at the potential its own law needs ([`oxidation_potential`]).
#[allow(clippy::too_many_arguments)]
#[must_use]
fn divide(
    w: &Working<'_>,
    s: &SpmState,
    pos: OuterShell,
    (e_n, e_p): (f64, f64),
    i_p: f64,
    rev: f64,
    p0: f64,
    dt: f64,
) -> Division {
    let m0 = s.metal_mol;
    let (i_n, i_dep, metal_end_mol) = divide_negative(w, m0, e_n, i_p, dt);
    let np = s.c_pos.len();
    let phi = |x: f64| {
        let k = if rev == 0.0 { x } else { x + rev };
        half(
            w,
            pos.at(w.j_pos(x)),
            np,
            &w.pos,
            w.j_pos(x),
            -k / w.pos.g.area_m2,
        )
    };
    let (i_pp, i_ox) = divide_positive(w, phi, e_p, i_p, p0);
    Division {
        i_p,
        i_n,
        i_pp,
        i_dep,
        i_ox,
        metal: m0 > 0.0 || i_dep != 0.0,
        metal_end_mol,
    }
}

/// [`divide`]'s negative half, `(i_n, i_dep, metal at the end)`, from the metal `m0` \[mol\] the
/// step starts with. The many-particle cell's negative is the same one particle and divides
/// here too ([`crate::ensemble`]).
#[must_use]
pub(crate) fn divide_negative(
    w: &Working<'_>,
    m0: f64,
    e_n: f64,
    i_p: f64,
    dt: f64,
) -> (f64, f64, f64) {
    if m0 > 0.0 {
        let per_amp = w.kappa * dt / FARADAY_C_PER_MOL;
        let cap = m0 / per_amp;
        let dep = i_p - e_n;
        if dep > cap {
            (i_p - cap, cap, 0.0)
        } else {
            (e_n, dep, (m0 - dep * per_amp).max(0.0))
        }
    } else if i_p < 0.0 && i_p < e_n {
        let dep = i_p - e_n;
        (e_n, dep, -dep * w.kappa * dt / FARADAY_C_PER_MOL)
    } else {
        (i_p, 0.0, 0.0)
    }
}

/// [`divide`]'s positive half for **one** particle, `(i_pp, i_ox)`: `phi(x)` is its potential
/// when it carries `x`, `e_p` its edge, `p0` its potential at `i_p`.
#[must_use]
pub(crate) fn divide_positive(
    w: &Working<'_>,
    phi: impl Fn(f64) -> f64,
    e_p: f64,
    i_p: f64,
    p0: f64,
) -> (f64, f64) {
    let onset = w.spm.overcharge.oxidation_onset_v;
    let capped = i_p < 0.0 && i_p < e_p;
    if !capped && (p0.is_nan() || p0 <= onset) {
        (i_p, 0.0)
    } else {
        let r = |x: f64| x + oxidation_current(w, phi(x)) - i_p;
        let lo = if capped { e_p } else { i_p };
        if capped && r(lo) > 0.0 {
            (e_p, i_p - e_p)
        } else {
            let mut hi = lo.max(0.0);
            let mut step = w.capacity_ah;
            let mut found = r(hi) > 0.0;
            for _ in 0..64 {
                if found {
                    break;
                }
                hi += step;
                step *= 2.0;
                found = r(hi) > 0.0;
            }
            if found {
                let x = bisect_rising(lo, hi, r);
                (x, i_p - x)
            } else {
                (i_p, 0.0)
            }
        }
    }
}

/// The division a read where no time passes holds: the shares the step that produced this
/// state left the reversal and the two outlets carrying, the particles the rest. The plain
/// division, bit for bit, on every cell never driven past an edge.
#[must_use]
fn stored_division(s: &SpmState, i: f64) -> Division {
    let i_p = stored_split(s, i);
    let metal = s.metal_mol > 0.0 || s.i_deposit_last != 0.0;
    if !metal && s.i_oxidise_last == 0.0 {
        return Division::plain(i_p, s.metal_mol);
    }
    Division {
        i_p,
        i_n: i_p - s.i_deposit_last,
        i_pp: i_p - s.i_oxidise_last,
        i_dep: s.i_deposit_last,
        i_ox: s.i_oxidise_last,
        metal,
        metal_end_mol: s.metal_mol,
    }
}

/// The negative's potential \[V against lithium\] with its outlet in play: intercalation's at
/// the particle's own current `i_n` (the kinetics carrying `i_n` and the reversal's share
/// `rev`), and — while metal is in play — the deposition law's overpotential counted from the
/// **lower** of lithium's 0 V and that potential.
///
/// The owner's decision of 2026-10-20 (`docs/plans/phase-13-past-full.md`): at every rate
/// above about C/400 a full graphite surface sits below 0 V against lithium (−0.07 V at C/100,
/// −0.31 V at 1C on the LG M50), and a law counted from 0 V would raise the electrode's
/// potential the moment it took over, so the cell's voltage would fall as more charge went
/// in. Counted from the lower of the two, the curve keeps falling with current at the edge;
/// where the full graphite sits above 0 V — late in a long overcharge, as the particle's bulk
/// fills — the law is Phase 12's as written.
#[must_use]
pub(crate) fn negative_potential(
    w: &Working<'_>,
    c_outer: f64,
    shells: usize,
    div: &Division,
    rev: f64,
) -> f64 {
    let k = if rev == 0.0 { div.i_n } else { div.i_n + rev };
    let phi = half(
        w,
        c_outer,
        shells,
        &w.neg,
        w.j_neg(div.i_n),
        k / w.neg.g.area_m2,
    );
    if div.metal {
        phi.min(0.0) + deposition_overpotential(w, div.i_dep)
    } else {
        phi
    }
}

/// The positive's potential \[V against lithium\]: the oxidation's, from its own law, while it
/// carries current (inside the edge that equals intercalation's at the shared root); else
/// intercalation's at the particle's own current.
#[must_use]
fn positive_potential(
    w: &Working<'_>,
    c_outer: f64,
    shells: usize,
    div: &Division,
    rev: f64,
) -> f64 {
    if div.i_ox != 0.0 {
        return oxidation_potential(w, div.i_ox);
    }
    let k = if rev == 0.0 { div.i_pp } else { div.i_pp + rev };
    half(
        w,
        c_outer,
        shells,
        &w.pos,
        w.j_pos(div.i_pp),
        -k / w.pos.g.area_m2,
    )
}

/// Terminal voltage \[V\] for a division, given each particle's outer shell **at that
/// particle's own flux** `(concentration, shell count)`. Exactly [`voltage_split`] where no
/// outlet is in play.
#[must_use]
fn voltage_div(
    w: &Working<'_>,
    neg: (f64, usize),
    pos: (f64, usize),
    div: &Division,
    i: f64,
) -> f64 {
    if !div.outlets() {
        return voltage_split(w, neg, pos, div.i_p, i);
    }
    let rev = i - div.i_p;
    let n = negative_potential(w, neg.0, neg.1, div, rev);
    let p = positive_potential(w, pos.0, pos.1, div, rev);
    p - n - i * w.r_contact
}

/// [`voltage_div`] from the stored profiles: the start of a step, its end once advanced, or a
/// read where no time passes. Exactly [`voltage`] where no outlet is in play.
#[must_use]
fn voltage_held(w: &Working<'_>, s: &SpmState, div: &Division, i: f64) -> f64 {
    if !div.outlets() {
        return voltage(w, s, div.i_p, i);
    }
    let outer = |c: &[f64]| (c[c.len() - 1], c.len());
    voltage_div(w, outer(&s.c_neg), outer(&s.c_pos), div, i)
}

/// The potential \[V\] the cell's heat and stored energy are counted against: each
/// electrode's [`energy_potential`] at the particles' bulk stoichiometries.
///
/// With an entropy coefficient the heat is `I·(U(T) − V) − I·T·∂U/∂T`, which is
/// `I·(this − V)` exactly, so [`heat_w`] and [`advance`]'s heat corrections read this in
/// place of [`equilibrium_voltage`] and need no separate reversible term — and the energy
/// ledger closes against the same potential, as it did before Phase 11. Read at the bulk,
/// where the irreversible heat always was; PyBaMM reads the entropy coefficient at each
/// particle's surface, and the two part only by its change across the surface-to-bulk gap.
/// Exactly [`equilibrium_voltage`]'s arithmetic on an electrode pair with no coefficient.
#[must_use]
fn energy_voltage(w: &Working<'_>, s: &SpmState) -> f64 {
    let x = mean_concentration(&s.c_neg) / w.neg.p.c_max_mol_per_m3;
    let y = mean_concentration(&s.c_pos) / w.pos.p.c_max_mol_per_m3;
    energy_potential(w.pos.p, y, w.spm.t_ref_k) - energy_potential(w.neg.p, x, w.spm.t_ref_k)
}

/// Equilibrium (open-circuit) voltage \[V\] at the particles' **mean** — bulk —
/// stoichiometry.
///
/// This is the "OCV" of the `V ≤ OCV` discharging property, and the potential the
/// cell's stored chemical energy is measured against. Deliberately not the surface
/// value: the surface-vs-bulk gap is an overpotential the cell gets back on
/// relaxation, not energy it has spent.
#[must_use]
fn equilibrium_voltage(w: &Working<'_>, s: &SpmState) -> f64 {
    let x = mean_concentration(&s.c_neg) / w.neg.p.c_max_mol_per_m3;
    let y = mean_concentration(&s.c_pos) / w.pos.p.c_max_mol_per_m3;
    ocp_at(w.pos.p, y, w.temp_k, w.spm.t_ref_k) - ocp_at(w.neg.p, x, w.temp_k, w.spm.t_ref_k)
}

/// The range of cell current \[A, discharge-positive\], `(lo, hi)`, over which both
/// particles' surfaces stay strictly inside the interval [`clamp_surface`] passes through
/// untouched — at the **end** of the step when `ends` carries that step's
/// [`OuterShell`]s, at the stored state otherwise.
///
/// # What this is the model saying about itself
/// Past **full**, nothing in this model described a surface outside this range until Phase
/// 13: the clamp held the surface at the edge, the tables stop there, and `V(i)` went
/// **flat** — it moved only through the kinetics and the contact resistance, not through the
/// lithium the step moved. Now each particle stops at its own edge on the charge side
/// ([`charge_edges`]) and an outlet takes the rest (`docs/plans/phase-13-past-full.md`).
/// Past **empty** that was true as well until `docs/plans/porous-reversal.md`.
/// Now this range's upper end, with the bulk's, is where the particles stop
/// ([`discharge_edge`]): beyond it they carry nothing more and the reversal carries the
/// rest down the chemistry's ramp, so the curve keeps falling. The measurements below are
/// from before that, on the discharge side, and are why the pack still holds a voltage or
/// power demand inside this range. A flat curve is not a harmless artefact to a solver
/// built on tangents. A tangent taken on it has almost no slope, so
/// the next pass puts almost any current there. Measured on the shipped LG M50: a 10 W
/// demand no cell at 35 % can meet for an hour was "met" at 57 A and 0.18 V, a root that
/// exists only on the flat stretch (the old engine found it one step later, at 1290 K); and
/// a 1S2P pack rested for 1e6 s after a 5 A discharge seeded its solve on that stretch and
/// ran to 1e9 A. [`first_pass_tangent`] and [`probe_at`]'s `hold` are what is done about
/// it, and each says why it goes no further.
///
/// # Closed form
/// The surface is affine in the flux the step carries: the outer shell is
/// `((t − k·j) − m)/d` (see [`OuterShell`]) and [`c_surface`] extrapolates half a shell
/// further along `j`, so `c_s = A − B·j` with `B > 0`. The flux is linear in the current
/// with a sign of its own on each electrode, so each surface gives one interval and the
/// window is their intersection. The affine rearrangement is not bit-identical to
/// [`half`]'s evaluation order, which does not matter for a boundary.
///
/// `None` when the intersection is empty or not finite — a state already past a limit at
/// zero current, which a snapshot or an overdriven previous step can leave behind, since
/// the profile itself is never clamped. The caller then has no window to hold to.
#[must_use]
fn current_window(
    w: &Working<'_>,
    s: &SpmState,
    ends: Option<(OuterShell, OuterShell)>,
) -> Option<(f64, f64)> {
    // One electrode's interval: `c_s(i) = A − B·g·i`, with `g` the flux per ampere.
    let side = |c: &[f64], side: &Side<'_>, outer: Option<OuterShell>, g: f64| {
        let n = c.len();
        let dr = side.p.particle_radius_m / n as f64;
        let extrapolate = 0.5 * dr / side.d_s;
        let (a, b) = match outer {
            Some(o) => ((o.t - o.m) / o.d, o.k / o.d + extrapolate),
            None => (c[n - 1], extrapolate),
        };
        let c_max = side.p.c_max_mol_per_m3;
        let bg = b * g;
        let at_edge = |edge: f64| (a - edge) / bg;
        let (x, y) = (
            at_edge((1.0 - SURFACE_EDGE) * c_max),
            at_edge(SURFACE_EDGE * c_max),
        );
        (x.min(y), x.max(y))
    };
    let (neg_end, pos_end) = match ends {
        Some((n, p)) => (Some(n), Some(p)),
        None => (None, None),
    };
    let (n_lo, n_hi) = side(&s.c_neg, &w.neg, neg_end, w.j_neg(1.0));
    let (p_lo, p_hi) = side(&s.c_pos, &w.pos, pos_end, w.j_pos(1.0));
    let (lo, hi) = (n_lo.max(p_lo), n_hi.min(p_hi));
    (lo.is_finite() && hi.is_finite() && lo < hi).then_some((lo, hi))
}

/// `i` pulled inside `(lo, hi)` by at least the tangent's difference step `h`, so a
/// quotient taken there straddles no flat stretch; the middle of a range too narrow for
/// that. Unchanged, bit for bit, when it is already that far inside.
#[must_use]
pub(crate) fn held(i: f64, (lo, hi): (f64, f64), h: f64) -> f64 {
    if hi - lo > 2.0 * h {
        i.clamp(lo + h, hi - h)
    } else {
        0.5 * (lo + hi)
    }
}

/// Backward-Euler radial diffusion over one step, by the Thomas algorithm.
///
/// `j_surf` is the molar flux \[mol/(m²·s)\] leaving the particle surface. The
/// system is symmetric positive-definite and diagonally dominant for any `dt > 0`,
/// which is what "unconditionally stable" means here — no pivoting, no step-size
/// bound.
///
/// # Discretisation
/// Shell `i` spans `[i·dr, (i+1)·dr]` with `dr = R_p/n`; the `4π` cancels out of
/// every term, so volumes are `(r_hi³ − r_lo³)/3` and face conductances are
/// `r²·D/dr`. The flux enters as a source on the outermost shell only. Summing the
/// rows shows the scheme conserves lithium exactly up to rounding: the total moles
/// change by exactly `−dt·R_p²·j_surf`, which is what makes the charge-conservation
/// property hold.
///
/// # Two scratch rows collapsed into one
/// `rhs` is built in place in `c` (it starts as `vol·c`), and the super-diagonal is
/// recomputed on demand in the back substitution rather than stored — it is one
/// multiply and it is never modified by the sweep. The sub-diagonal needs no row at
/// all: `lo[i]` and `up[i−1]` are the same face and therefore the same number. What
/// is left is the modified diagonal, which the sweep does overwrite, and that is the
/// single fixed-size row this function stands up.
pub fn diffuse(c: &mut [f64], r_p: f64, d_s: f64, j_surf: f64, dt: f64) {
    // A zero-length step must leave the profile **bit-identically** alone, and
    // arithmetic alone does not deliver that. Every off-diagonal carries a `dt`
    // factor, so at `dt = 0` the system collapses to the diagonal one — but solving
    // it still evaluates `(c·vol)/vol`, and multiplying and dividing by the same
    // `f64` is not the identity: it lands one ULP off for a good fraction of inputs.
    // That is enough to make a *probe* step move a pack, and the suite is full of
    // probe steps (see `advance`'s note on `i_last`, and
    // `a_zero_length_step_does_not_mutate_an_spm_cell`). Found by a perturbation
    // hunting something else, which is the only reason it is not still here.
    //
    // Non-finite `dt` takes the same exit: `step` may not panic, and there is no
    // meaningful profile to solve for.
    if dt.is_nan() || dt <= 0.0 {
        return;
    }
    let n = c.len();
    let dr = r_p / n as f64;
    let mut diag = [0.0_f64; MAX_SHELLS];
    let outer = forward_sweep(c, &mut diag, r_p, d_s, dt);
    // Back substitution. Its first row is the outer shell's, which is the one row the
    // flux enters — see [`OuterShell`] for why it is evaluated there and not inline.
    c[n - 1] = outer.at(j_surf);
    for i in (0..n - 1).rev() {
        let r = (i + 1) as f64 * dr;
        let up = -dt * (r * r * d_s / dr);
        c[i] = (c[i] - up * c[i + 1]) / diag[i];
    }
}

/// The outermost shell's concentration \[mol/m³\] at the **end** of a backward-Euler
/// [`diffuse`] step, as a function of the surface flux that step carries.
///
/// The flux enters the tridiagonal system on the outer row alone, and the forward sweep
/// never carries that row's right-hand side anywhere else, so after the sweep the outer
/// shell is `((t − k·j) − m) / d` with nothing else depending on `j`. That affine form is
/// what lets [`probe_at`] ask "where would the surface be at the end of this step, at this
/// current?" for a handful of currents at the cost of one sweep — and, because
/// [`diffuse`] evaluates its own outer row through [`Self::at`] too, the answer is
/// **bit-for-bit** the outer shell `advance` then produces at that current.
#[derive(Clone, Copy, Debug)]
pub(crate) struct OuterShell {
    /// `vol · c_old` of the outer shell: its right-hand side before the flux.
    pub(crate) t: f64,
    /// `dt · R_p²`: how much a unit of flux removes from that right-hand side.
    pub(crate) k: f64,
    /// What eliminating the shell beneath subtracts from it.
    pub(crate) m: f64,
    /// The outer row's diagonal after elimination.
    pub(crate) d: f64,
}

impl OuterShell {
    /// The outer shell's end-of-step concentration \[mol/m³\] under surface flux `j`
    /// \[mol/(m²·s)\].
    pub(crate) fn at(self, j: f64) -> f64 {
        ((self.t - self.k * j) - self.m) / self.d
    }
}

/// The forward (elimination) sweep of [`diffuse`], over every row but leaving the outer
/// one's flux-dependent right-hand side unevaluated — see [`OuterShell`].
///
/// Overwrites `c[..n−1]` with the swept right-hand sides and `diag[..n]` with the swept
/// diagonal, which is exactly the working state [`diffuse`]'s back substitution needs.
/// Requires `dt > 0` and `MIN_SHELLS ≤ c.len() ≤ MAX_SHELLS`; both callers guarantee them.
pub(crate) fn forward_sweep(
    c: &mut [f64],
    diag: &mut [f64; MAX_SHELLS],
    r_p: f64,
    d_s: f64,
    dt: f64,
) -> OuterShell {
    let n = c.len();
    debug_assert!((MIN_SHELLS..=MAX_SHELLS).contains(&n));
    let dr = r_p / n as f64;
    // Face conductance below shell `i` — equivalently above shell `i-1`, which is
    // why one closure serves both diagonals.
    let g_face = |i: usize| {
        let r = i as f64 * dr;
        r * r * d_s / dr
    };
    let mut outer = OuterShell {
        t: 0.0,
        k: 0.0,
        m: 0.0,
        d: 1.0,
    };
    // Forward sweep, building the row and eliminating it in the same pass.
    for i in 0..n {
        let r_lo = i as f64 * dr;
        let r_hi = (i + 1) as f64 * dr;
        let vol = (r_hi * r_hi * r_hi - r_lo * r_lo * r_lo) / 3.0;
        let g_lo = if i == 0 { 0.0 } else { g_face(i) };
        let g_hi = if i == n - 1 { 0.0 } else { g_face(i + 1) };
        diag[i] = vol + dt * (g_lo + g_hi);
        // lo[i] = -dt·g_lo = up[i-1].
        let m = if i > 0 { -dt * g_lo / diag[i - 1] } else { 0.0 };
        if i > 0 {
            diag[i] -= m * (-dt * g_lo);
        }
        if i == n - 1 {
            outer = OuterShell {
                t: c[i] * vol,
                k: dt * r_hi * r_hi,
                m: m * c[i - 1],
                d: diag[i],
            };
        } else {
            c[i] *= vol;
            if i > 0 {
                c[i] -= m * c[i - 1];
            }
        }
    }
    outer
}

/// Ground-truth state of charge, in \[0, 1\]: the negative particle's mean
/// stoichiometry mapped onto its usable window.
///
/// # This is a readout, not a counter
/// An equivalent circuit *stores* SOC and coulomb-counts it, so `∫I·dt = ΔSOC·Q` is
/// arithmetic. Here it is derived from the lithium actually in the particle, so the
/// same identity is a *result* — and only an approximate one under load, because
/// the voltage cut-off arrives while the surface runs ahead of the bulk. The
/// meaning is unchanged from the one [`crate::Telemetry::soc_true`] fixed at v6:
/// the fraction of the capacity this cell has **today**. The multiplier aging does not
/// move the window, so a faded cell still reads `1.0` when full; it simply holds fewer
/// amp-hours between the same two readings. The SEI film does move it — its lithium is
/// gone from the negative, which now fills only to `stoich_max − δx` (see [`film_shift`])
/// — and the window is read short at the top by exactly that, so a filmed cell reads
/// `1.0` at its own full too.
///
/// Clamped, because the window is the *usable* range rather than a physical bound —
/// an overcharged particle really can sit past `stoich_max`, up to its `c_max`, where it
/// stops and deposits metal (Phase 13); [`raw_soc`] counts that metal as stored charge.
#[must_use]
pub(crate) fn soc(s: &SpmState, spm: &SpmParams) -> f64 {
    raw_soc(s, spm).clamp(0.0, 1.0)
}

/// [`soc`] before the clamp — the value that says whether a limit was passed.
///
/// Metal deposited past full ([`SpmState::metal_mol`]) is stored charge and is counted as
/// lithium in the negative, as Phase 12's reaction cell counts its reversible metal.
#[must_use]
fn raw_soc(s: &SpmState, spm: &SpmParams) -> f64 {
    let e = &spm.negative;
    let x = mean_concentration(&s.c_neg) / e.c_max_mol_per_m3;
    let x = if s.metal_mol > 0.0 {
        x + s.metal_mol / (e.c_max_mol_per_m3 * Geometry::of(spm, e).volume_m3)
    } else {
        x
    };
    cell_window_fraction_neg(s, spm, x)
}

/// Where a **negative**-electrode stoichiometry sits on its usable window, as a
/// fraction — the mapping [`soc`] is built from, before its clamp.
///
/// Rising: the negative electrode is emptied by a discharge, so its stoichiometry runs
/// the same direction as state of charge.
///
/// **Unclamped**, and every caller has to know it. [`soc`] applies the clamp itself
/// because the window is the *usable* range rather than a physical bound; a
/// **difference** of two of these must not, because a clamp on one side and not the
/// other stops being a gradient and starts being the clamp. Measured: after a 3 C
/// overcharge at rest, a uniform pack reads `1.186667` here and `1.000000` from
/// [`soc`], so differencing the two shows a standing `+0.186667` that no rest removes
/// and that is not a gradient at all. See [`surface_gap`].
#[must_use]
pub(crate) fn window_fraction_neg(stoich: f64, e: &ElectrodeParams) -> f64 {
    (stoich - e.stoich_min) / (e.stoich_max - e.stoich_min)
}

/// Where a **positive**-electrode stoichiometry sits on its usable window, as a
/// fraction. The sibling of [`window_fraction_neg`]; read that doc for the clamp.
///
/// Falling: the positive electrode is *filled* by a discharge, so its stoichiometry
/// runs backwards against state of charge — which is the direction
/// [`SpmState::new`] and `DfnState::new` both seed it in.
///
/// That reversal is not a detail to normalise away. It is what makes a `bulk − surface`
/// gap read **positive on discharge on both electrodes** with no sign fixed up by the
/// caller: a discharging negative particle has a surface *below* its bulk and a
/// discharging positive particle has one *above*, and the two mappings turn both into
/// the same statement — the surface is further through the discharge than the bulk is.
#[must_use]
pub(crate) fn window_fraction_pos(stoich: f64, e: &ElectrodeParams) -> f64 {
    (e.stoich_max - stoich) / (e.stoich_max - e.stoich_min)
}

/// Total overpotential \[V\], discharge-positive: everything between the
/// equilibrium voltage at bulk stoichiometry and the terminal that is **not** the
/// instantaneous ohmic drop.
///
/// For this model that is the concentration overpotential (bulk OCP minus surface
/// OCP, on both electrodes) plus the two Butler–Volmer overpotentials — the
/// quantity [`crate::CellView::overpotential_v`] reports, and the direct analogue of
/// an equivalent circuit's `Σ V_rc`. Evaluated at [`SpmState::i_last`], which is the
/// current the state it is reading was produced by.
///
/// Non-zero at rest while a particle is still relaxing, and that is the point: an
/// SPM's polarization outlives the current that caused it, exactly as an RC pair's
/// does.
#[must_use]
pub(crate) fn overpotential_v(
    s: &SpmState,
    spm: &SpmParams,
    eff_r0_factor: f64,
    eff_capacity_ah: f64,
) -> f64 {
    let w = working_at(s, spm, eff_r0_factor, eff_capacity_ah);
    let i = s.i_last;
    // The particles' own: the reversal ramp is a separate channel's voltage, not theirs.
    equilibrium_voltage(&w, s) - voltage_held(&w, s, &stored_division(s, i), i) - i * w.r_contact
}

/// Bulk minus surface stoichiometry on each electrode, `(negative, positive)`, both on
/// the window [`soc`] uses and both **discharge-positive**.
///
/// The concentration half of [`overpotential_v`], reported as the gradient itself
/// rather than as the voltage it costs. Evaluated at [`SpmState::i_last`] — the current
/// the state it reads was produced by — so a zero-length probe step, which never writes
/// `i_last`, leaves this reading whatever the last real step left it. On a pack that has
/// never stepped that is exactly `0.0` on both electrodes, and it is a true zero: a
/// uniform particle has no gradient.
///
/// # Why a difference and not a level
/// A surface *level* on this window leaves \[0, 1\] — measured at `1.161385` here on a
/// 3 C overcharge, and past `stoich_max` there is no window left to be a fraction of.
/// A difference of two unclamped fractions on the same window has no such bound to
/// break, is not a state of charge, and relaxes to exactly `0.0` at rest in every case
/// measured including that one. See [`window_fraction_neg`] for what a clamp on one
/// side alone does to it.
///
/// # Resistance growth deliberately does not enter
/// No `eff_r0_factor` argument, unlike [`overpotential_v`]: it would reach only `m_ref`
/// and `r_contact`, and a concentration gradient is set by diffusion and the flux
/// boundary — neither of which is a resistance. `eff_capacity_ah` **does** enter, through
/// `κ`: how much active material a cell holds decides what flux a given current is.
/// Same reasoning, and the same shape, as [`advance`]'s own note on the argument.
#[must_use]
pub(crate) fn surface_gap(s: &SpmState, spm: &SpmParams, eff_capacity_ah: f64) -> (f64, f64) {
    let w = Working::new(spm, s.temp_k, 1.0, eff_capacity_ah);
    let n = &spm.negative;
    let p = &spm.positive;
    // Past full each particle's surface sits along its own flux, without its outlet's share
    // (exactly `i_last` on a cell never charged past full).
    let own = |share: f64| {
        if share == 0.0 {
            s.i_last
        } else {
            s.i_last - share
        }
    };
    let cs_n = c_surface(
        &s.c_neg,
        n.particle_radius_m,
        w.neg.d_s,
        w.j_neg(own(s.i_deposit_last)),
    );
    let cs_p = c_surface(
        &s.c_pos,
        p.particle_radius_m,
        w.pos.d_s,
        w.j_pos(own(s.i_oxidise_last)),
    );
    (
        cell_window_fraction_neg(s, spm, mean_concentration(&s.c_neg) / n.c_max_mol_per_m3)
            - cell_window_fraction_neg(s, spm, cs_n / n.c_max_mol_per_m3),
        window_fraction_pos(mean_concentration(&s.c_pos) / p.c_max_mol_per_m3, p)
            - window_fraction_pos(cs_p / p.c_max_mol_per_m3, p),
    )
}

/// Heat generated inside this cell \[W\] at current `i`, given the terminal voltage
/// `v_terminal` the pack's solve produced for it.
///
/// Same two terms as the equivalent circuit's [`crate::ecm::cell_heat_w`], in the
/// *general* form that one's doc comment derives:
///
/// * **Irreversible** `I·(U_eq − V)`, the whole overpotential heat — kinetic,
///   concentration and ohmic together. There is no `I²·R0 + I·ΣV_rc` decomposition
///   here because there is no `R0` and no RC pair; the general form is the only one
///   available, and it is the one that keeps the pack energy balance closing.
/// * **Reversible (entropic)** `−I·T·∂U/∂T`, with the cell's `∂U/∂T` assembled from
///   the two half-cell entropy coefficients as `∂U_p/∂T − ∂U_n/∂T`.
///
/// Computed as their sum in one expression, `I·(energy_voltage − V)`: with `U` read at
/// the cell's temperature the two terms are exactly that (see [`energy_voltage`]), and an
/// electrode pair with no entropy coefficient gets the irreversible term's arithmetic
/// alone, as it did before Phase 11.
///
/// An **estimate**, read at the start-of-step equilibrium voltage against the end-of-step
/// node, and so wrong at a long step by the equilibrium voltage's fall across it.
/// [`advance`] returns the two corrections the pack adds to it, read off this cell's own
/// curve rather than the node; see `docs/plans/spm-end-of-step.md`.
#[must_use]
pub(crate) fn heat_w(
    s: &SpmState,
    spm: &SpmParams,
    eff_r0_factor: f64,
    eff_capacity_ah: f64,
    i: f64,
    v_terminal: f64,
) -> f64 {
    let w = Working::new(spm, s.temp_k, eff_r0_factor, eff_capacity_ah);
    i * (energy_voltage(&w, s) - v_terminal)
}

/// This cell's Thévenin **tangent** `(E, R)` at [`SpmState::i_last`]: the linear
/// source `V ≈ E − i·R` that best matches `V(i)` at the previous step's operating
/// point.
///
/// `R = −dV/di` by central difference, then `E = V(i*) + i*·R` so the tangent
/// passes through the evaluated point. Note this is exactly the reconstruction that
/// [`crate::CellModel::source`]'s doc forbids the *ECM* arm from doing — there it
/// would lose bits off an already-exact answer, here there is no exact answer to
/// lose, and `E` has to be built this way for the line to touch the curve.
///
/// # Why a numerical derivative
/// `V(i)` runs through two `asinh` terms and two piecewise-linear table lookups; an
/// analytic Jacobian would have to differentiate the tables, and a tangent taken
/// against a *different* function than the one evaluated is worse than a difference
/// quotient taken against the same one. The step is scaled to the cell's own
/// capacity (a micro-C-rate), which leaves the quotient eight significant digits of
/// headroom.
///
/// # Purity
/// A pure function of cell state and the two scale factors — `i_last` is *state*,
/// which is what lets [`crate::pack`]'s `SourceCache` memoise this the same way it
/// memoises the equivalent circuit's exact source. [`source_at`] is the same
/// function with the operating point supplied instead, and it is deliberately
/// **not** memoisable for exactly that reason.
#[must_use]
pub(crate) fn source(
    s: &SpmState,
    spm: &SpmParams,
    rev: &ReversalParams,
    eff_r0_factor: f64,
    eff_capacity_ah: f64,
) -> (f64, f64) {
    source_at(s, spm, rev, eff_r0_factor, eff_capacity_ah, s.i_last)
}

/// [`source`], but tangent to `V(i)` at the caller's operating point `i` rather
/// than at [`SpmState::i_last`].
///
/// This is what the pack's nonlinear solve iterates on: each pass re-takes every
/// cell's tangent at the current the previous pass assigned it, and the fixed point
/// — tangent taken at the current it predicts — is the nonlinear solution. See
/// `Pack::step`.
///
/// **Not a pure function of state**, and that is the whole difference from
/// [`source`]: `i` is an in-flight iterate, which is precisely what `SourceCache`'s
/// invariant rules out. Nothing computed here may be written into that memo.
#[must_use]
pub(crate) fn source_at(
    s: &SpmState,
    spm: &SpmParams,
    rev: &ReversalParams,
    eff_r0_factor: f64,
    eff_capacity_ah: f64,
    i: f64,
) -> (f64, f64) {
    // `dt = 0`: the start-of-step curve, which is what a tangent that has to be a pure
    // function of state (see [`source`]) can be taken on. The pack's iteration re-takes
    // every tangent on the end-of-step curve from its first probe on.
    probe_at(s, spm, rev, eff_r0_factor, eff_capacity_ah, i, 0.0, false).1
}

/// Where the curve is at `i` over a step of `dt` seconds, and what straight line touches it
/// there: `(V(i), (E, R))`.
///
/// # The curve is the end-of-step one
/// With `dt > 0`, `V(i)` is the terminal voltage at the **end** of a step carrying `i`
/// throughout — the particles diffused under that current's flux by the same
/// backward-Euler sweep [`advance`] runs, bit for bit (see [`OuterShell`]). So the pack's
/// split and its demand solve are backward Euler on the cells' coupling through their
/// shared node, as they already were for the `Dfn` and became for the equivalent circuit
/// in `docs/plans/end-of-step-split.md`. The tangent's `R` therefore carries the lithium
/// the step moves as well as the kinetics: a long step's `R` is large, and a parallel
/// group's circulation is damped rather than amplified.
///
/// Read at the start of the step instead, the curve was explicit Euler on that coupling.
/// A scattered 1S3P LG M50 at a one-hour step read 10 000 K by its fourth step and
/// −1.2e9 V by its fifth; a voltage hold charged at 37.7 A whatever the step length,
/// which at ten minutes put the cell at 443 K in one step.
///
/// `dt <= 0` (and a `NaN` `dt`) reads the stored state instead: no time passes, so there
/// is no end of the step to read, and [`diffuse`] is refused the same way. That is the
/// path a zero-length probe step takes, and it keeps such a step bit-for-bit what it was.
///
/// # `hold`: the demands whose operating point the engine chooses
/// With `hold`, a probe outside [`current_window`] is taken at the nearest current inside
/// it instead — both the voltage and the tangent. The pack asks for that under
/// [`crate::Demand::Power`] and [`crate::Demand::Voltage`], and the reason is who picks the
/// current. A current demand's caller picks it, and a cell it really drives past empty is
/// solved out there, as it must be — on the reversal since `docs/plans/porous-reversal.md`,
/// on a flat curve before it. Under the other two the engine picks it, and before the
/// reversal the flat stretch is where its iteration got lost:
///
/// * **Power.** The flat stretch holds a root the physics does not: a 10 W hour from an
///   LG M50 at 35 %, whose true best is under 5 W, was "met" at 57 A and 0.18 V and ran
///   away to 1000 K. Held, an unreachable power lands at the most the cell can deliver.
/// * **Voltage.** The answer is never out there, but the iteration's intermediate currents
///   were. Holding a scattered 1S3P or a 4S2P at a target low in the window for one hour,
///   the solve wandered onto the flat curve and ran to 1e8–5e9 A; 63 of 405 hour-long holds
///   across the window finished unconverged, most of them unbounded. Held: 1 of 405, at
///   4.7 A.
///
/// A fixed point inside the range is untouched by the hold, so every reachable demand
/// solves exactly as before. The cost is a target the cell cannot reach inside its range
/// within the step — a 2.5 V hold at a one-second step asks for more than 200 A — which
/// now stops at the edge of the range and raises `SOLVE_UNCONVERGED`, where it used to
/// converge out on the flat curve. That moved a 1 s sweep of the same holds from 4 to 28
/// unconverged of 405, every one bounded (≤ 660 A pack current, ≤ 312 K). A pack whose
/// demand is met only by driving one weak cell past empty fails the same way.
#[must_use]
// `rev` made it eight, and bundling the scale factors to silence that would hide which arrive
// combined and which split — `CellModel::advance`'s reasoning, which `dfn::probe_at` cites too.
#[allow(clippy::too_many_arguments)]
pub(crate) fn probe_at(
    s: &SpmState,
    spm: &SpmParams,
    rev: &ReversalParams,
    eff_r0_factor: f64,
    eff_capacity_ah: f64,
    i: f64,
    dt: f64,
    hold: bool,
) -> (f64, (f64, f64)) {
    let w = working_at(s, spm, eff_r0_factor, eff_capacity_ah);
    let end = if dt.is_nan() || dt <= 0.0 {
        None
    } else {
        Some(step_ends(s, spm, &w, dt))
    };
    // Past empty the particles carry only what empties their bulk, and the rest goes down
    // the reversal ramp (see [`split`]). Inside the window this is `(i, 0.0)` and the curve
    // is the particles' alone, bit for bit.
    // Each edge is taken only for a current that reads it, on the side the difference
    // quotient's furthest point reaches: a charge never reads the discharge edge, nor a
    // discharge the charge edges, and each costs two means over the shells.
    let h = 1.0e-6 * eff_capacity_ah;
    let i = match current_window(&w, s, end) {
        Some(range) if hold && end.is_some() => held(i, range, h),
        _ => i,
    };
    let hi = match end {
        Some(e) if reads_discharge_edge(s, i + h) => discharge_edge(&w, s, e, dt),
        _ => f64::INFINITY,
    };
    // Past full each particle stops at its own edge and an outlet takes the rest (see
    // [`divide`]). Inside the window the division is the plain one and the curve below is the
    // old expression, bit for bit, at the cost of the comparisons `divide` makes.
    // The lowest share `divide` can be handed over the quotient's three points: the split at
    // the lowest of them, or a discharge edge that is itself below zero (a bulk already past
    // empty), which is all the particles carry above it.
    let edges = end.map(|e| {
        let low = split(&w, s, hi, i - h, dt).0.min(hi);
        needed_charge_edges(&w, s, e, low, dt)
    });
    let (nn, np) = (s.c_neg.len(), s.c_pos.len());
    let curve = |i: f64| match (end, edges) {
        (Some((neg, pos)), Some(edges)) => {
            let (i_p, d) = split(&w, s, hi, i, dt);
            let p0 = half(
                &w,
                pos.at(w.j_pos(i_p)),
                np,
                &w.pos,
                w.j_pos(i_p),
                -i / w.pos.g.area_m2,
            );
            let div = divide(&w, s, pos, edges, i_p, i - i_p, p0, dt);
            let v = if div.outlets() {
                voltage_div(
                    &w,
                    (neg.at(w.j_neg(div.i_n)), nn),
                    (pos.at(w.j_pos(div.i_pp)), np),
                    &div,
                    i,
                )
            } else {
                let n = half(
                    &w,
                    neg.at(w.j_neg(i_p)),
                    nn,
                    &w.neg,
                    w.j_neg(i_p),
                    i / w.neg.g.area_m2,
                );
                p0 - n - i * w.r_contact
            };
            v - reversal_drop(&w, rev, d)
        }
        _ => voltage_held(&w, s, &stored_division(s, i), i) - reversal_drop(&w, rev, s.soc_deficit),
    };
    let r = -(curve(i + h) - curve(i - h)) / (2.0 * h);
    // `V` is strictly decreasing in `i`, so `r > 0` on any state the model can
    // reach. The floor is not physics — it is the guarantee the pack solve needs
    // (it divides by `r`) held up on a state that has been driven somewhere
    // pathological, so that `step` reports a bad number rather than panicking or
    // returning NaN. See `CLAUDE.md`'s "never panics" rule.
    const R_FLOOR_OHMS: f64 = 1.0e-9;
    let r = if r.is_finite() && r > R_FLOOR_OHMS {
        r
    } else {
        R_FLOOR_OHMS
    };
    let v = curve(i);
    (v, (v + i * r, r))
}

/// Both particles' [`OuterShell`]s for a step of `dt` seconds (`dt > 0`): one forward sweep
/// per particle, each on a stack copy of its profile, so this allocates nothing and mutates
/// nothing. The shell count was checked against `MAX_SHELLS` at construction.
fn step_ends(s: &SpmState, spm: &SpmParams, w: &Working<'_>, dt: f64) -> (OuterShell, OuterShell) {
    let sweep = |c: &[f64], r_p: f64, d_s: f64| {
        let mut row = [0.0_f64; MAX_SHELLS];
        let mut diag = [0.0_f64; MAX_SHELLS];
        let row = &mut row[..c.len()];
        row.copy_from_slice(c);
        forward_sweep(row, &mut diag, r_p, d_s, dt)
    };
    (
        sweep(&s.c_neg, spm.negative.particle_radius_m, w.neg.d_s),
        sweep(&s.c_pos, spm.positive.particle_radius_m, w.pos.d_s),
    )
}

/// The range of cell current \[A, discharge-positive\] over which a step of `dt` seconds
/// (`dt > 0`) leaves both particles' **bulk** — their mean stoichiometry — between the
/// chemistry's empty and full, `stoich_min` and `stoich_max`: the same edges
/// [`soc`] reads 0 and 1 at, so the range adds no constant of its own.
///
/// Closed form, from conservation: [`diffuse`] changes a particle's lithium by exactly the
/// flux it is handed, so its mean concentration ends the step at `c̄ − 3·dt·j/R_p`, affine
/// in the current through `j`. The interval may exclude zero — a cell a current demand
/// already drove past empty — and may be empty or not finite on a state no step reaches;
/// the caller intersects it and checks.
#[must_use]
fn bulk_window(w: &Working<'_>, s: &SpmState, dt: f64) -> (f64, f64) {
    let side = |c: &[f64], side: &Side<'_>, j_per_amp: f64| {
        let c_max = side.p.c_max_mol_per_m3;
        let now = mean_concentration(c);
        let per_amp = 3.0 * dt * j_per_amp / side.p.particle_radius_m;
        let at_edge = |stoich: f64| (now - stoich * c_max) / per_amp;
        let (x, y) = (at_edge(side.p.stoich_min), at_edge(side.p.stoich_max));
        (x.min(y), x.max(y))
    };
    let (n_lo, n_hi) = side(&s.c_neg, &w.neg, w.j_neg(1.0));
    let (p_lo, p_hi) = side(&s.c_pos, &w.pos, w.j_pos(1.0));
    (n_lo.max(p_lo), n_hi.min(p_hi))
}

/// The range of cell current \[A, discharge-positive\] the pack holds a voltage or power
/// demand to over a step of `dt` seconds: the currents over which both surfaces end the
/// step inside the interval [`clamp_surface`] leaves alone ([`current_window`], the range
/// [`held`] holds a probe to) **and** both particles' bulk stays between empty and full
/// ([`bulk_window`]), **pulled in by the tangent's difference step**, so a current the
/// pack commits at its edge is one a probe reads exactly.
///
/// The surface range alone is too wide for the pack: its edge is where a surface reaches
/// an empty or full particle, well past the chemistry's declared empty, and a 10 W hour
/// from 35 % held to it ended at 0.90 V past empty (`docs/plans/spm-pack-window.md`). The
/// bulk range is the `Dfn`'s rule, [`crate::dfn::current_window`], and adds no constant.
///
/// `None` on a step where no time passes, where [`current_window`] has no range, and
/// where the two ranges do not overlap in a finite interval.
#[must_use]
pub(crate) fn step_current_window(
    s: &SpmState,
    spm: &SpmParams,
    eff_r0_factor: f64,
    eff_capacity_ah: f64,
    dt: f64,
) -> Option<(f64, f64)> {
    if dt.is_nan() || dt <= 0.0 {
        return None;
    }
    let w = Working::new(spm, s.temp_k, eff_r0_factor, eff_capacity_ah);
    let (s_lo, s_hi) = current_window(&w, s, Some(step_ends(s, spm, &w, dt)))?;
    let (b_lo, b_hi) = bulk_window(&w, s, dt);
    let (lo, hi) = (s_lo.max(b_lo), s_hi.min(b_hi));
    if !(lo.is_finite() && hi.is_finite() && lo < hi) {
        return None;
    }
    let h = 1.0e-6 * eff_capacity_ah;
    Some(if hi - lo > 2.0 * h {
        (lo + h, hi - h)
    } else {
        let mid = 0.5 * (lo + hi);
        (mid, mid)
    })
}

/// The tangent a pack's **first** pass aggregates this cell from on a step of `dt`: the
/// end-of-step curve's (see [`probe_at`]), taken at the current the cell last carried —
/// **pulled back inside [`current_window`]** if the step would take it out.
///
/// The last current is the natural place to start: a steady demand converges in one
/// pass from it. But it was chosen for the previous step's length, and on a much longer
/// step it can empty or overfill the particle several times over. There the curve was
/// flat — past full too, until Phase 13 — a tangent to it has almost no slope, and the pass it
/// seeds puts almost any current anywhere. Measured on the shipped LG M50: a 1S2P pack rested for 1e6 s after
/// a 5 A discharge seeded at 5 A and ran to 1e9 A on its first rest step, and to NaN
/// after it (the start-of-step engine did the same one step later). Pulled back to the
/// range — a few milliamps at that step length — the same step converges.
///
/// Under a current demand only the **seed** is held to the range, not the iteration's own
/// probes, because a current demand that really does drive a cell past empty has its answer
/// out there, on the reversal, and a solve held away from it would never converge on it.
/// Power and voltage demands hold their probes too; see [`probe_at`]. Past full the outlets
/// carry what a particle cannot (`docs/plans/phase-13-past-full.md`).
#[must_use]
pub(crate) fn first_pass_tangent(
    s: &SpmState,
    spm: &SpmParams,
    rev: &ReversalParams,
    eff_r0_factor: f64,
    eff_capacity_ah: f64,
    dt: f64,
) -> (f64, f64) {
    let mut i = s.i_last;
    if !dt.is_nan() && dt > 0.0 {
        let w = Working::new(spm, s.temp_k, eff_r0_factor, eff_capacity_ah);
        let ends = step_ends(s, spm, &w, dt);
        // Only a cell that could rest through the step inside its range is pulled back
        // into it. One already past a limit has no range near zero to be pulled into,
        // and its answer is out past its edge, where the last current already is.
        if let Some(range) =
            current_window(&w, s, Some(ends)).filter(|&(lo, hi)| lo < 0.0 && 0.0 < hi)
        {
            i = held(i, range, 1.0e-6 * eff_capacity_ah);
        }
    }
    probe_at(s, spm, rev, eff_r0_factor, eff_capacity_ah, i, dt, false).1
}

/// Advance both particles by `dt` seconds under the current `i` the pack solve
/// assigned this cell, and record it as the next tangent's operating point.
///
/// Returns the SOC-clamp flags, on the same contract as [`crate::ecm::coulomb_step`]
/// — but note what is and is not clamped. The concentration profile is **never**
/// clamped. Past **full**, since Phase 13 (`docs/plans/phase-13-past-full.md`), each
/// particle carries no more than takes it to its edge — the negative's surface or bulk to
/// `c_max`, the positive's to empty — and [`divide`] sends the rest to an outlet: lithium
/// deposited as metal ([`SpmState::metal_mol`]) at the negative, the electrolyte oxidised
/// at the positive, which also runs by potential before its edge. `SOC_CLAMPED_HIGH` is
/// raised when the readout is past its window or an outlet carried charge on the step, and
/// `PLATING_RISK` on one that deposited.
/// The metal is stored charge: a discharge strips it before the particle gives any of its
/// own, and at rest the particle takes it back as fast as its surface allows.
///
/// Past **empty** it is the other way round, since `docs/plans/porous-reversal.md`: the
/// particles carry only what [`split`] gives them, the rest of the current goes into
/// [`SpmState::soc_deficit`], and `SOC_CLAMPED_LOW` is raised for as long as a deficit is
/// carried. So a particle never holds less lithium than none.
///
/// `i_last` is written only when time actually passed. A zero-length probe step
/// mutates nothing — the diffusion solve is already a no-op at `dt = 0` by
/// arithmetic, and this is the one line that would not have been.
///
/// # The heat terms it hands back
/// Alongside the flags, two voltages \[V\] the pack turns into heat by multiplying by
/// `i` — the porous-electrode counterparts of the equivalent circuit's
/// `rc_delta_v` and `rc_mean_excess_v` (see [`crate::ecm::Advanced`]). The pack's first
/// estimate of this cell's heat is [`heat_w`], `i·(U_eq,start − v_node)`, and since
/// [`probe_at`] reads the end-of-step curve, `v_node` is the step's **last** instant. That
/// pairs a start-of-step equilibrium with an end-of-step terminal, and so books the fall
/// of the equilibrium voltage across the step — stored energy leaving through the
/// terminals — as heat. Measured on a 1S3P LG M50 at C/5: 303.3 K after one one-hour step
/// against 299.5 K after sixty one-minute ones.
///
/// The two corrections replace that estimate with ones read off the **curve alone**, so
/// that `v_node` cancels out of both:
///
/// * **`delta_v`** makes what the pack *reports* `i·(U_eq,end − V_end(i))`: the
///   end-of-step heat, which pairs with the terminal voltage the pack reports for this
///   cell — also read off the end-of-step state — in the energy ledger.
/// * **`mean_excess_v`** makes what the thermal network integrates
///   `½·i·[(U_eq,start − V_start(i)) + (U_eq,end − V_end(i))]`, the mean of the step's
///   first and last instants. A **trapezoid, stated rather than hidden**: unlike an RC
///   pair, the particle's overpotential has no closed-form step mean. Its concentration
///   part grows roughly as `√t` from a relaxed cell, whose true mean is two thirds of its
///   end value, not the trapezoid's half.
///
/// Why not trust `v_node`: it is on the curve only when the pack's solve converged. When
/// it did not — `SOLVE_UNCONVERGED`, which `solve_safeguard.rs` records on ordinary
/// voltage holds — the node and the curve part company, and a correction that assumed
/// they agree fed the thermal network heat the cell never made (a cell cooled to 189 K
/// under load, measured). The cell's own curve is the physics; the node is the solver's
/// estimate of it.
///
/// Both are exactly `0.0` at `dt <= 0`, which keeps a zero-length probe step bit-for-bit
/// what it was.
///
/// # And a third, in watts
/// Past the edge part of the current is the reversal's, and `i·(U_eq − V)` books all of
/// it at the particles' equilibrium. The last pair returned is the reversal channel's own
/// share, `i_d·(OCV_d(d) − U_eq)`, at the end of the step and as the step's trapezoid —
/// the pack adds them as [`crate::ecm::Advanced`]'s `reversal_w` and `reversal_mean_w`.
/// Watts and not volts because at rest the particle can be paying the deficit back at zero
/// terminal current, which no voltage times `i` can express. Exactly `0.0` on every step
/// with no current past the edge.
///
/// Past full the same two slots carry the outlets' share too, `−i_ox·U_p + i_dep·U_n` at
/// the particles' bulk: the oxidation moves no lithium out of the positive, and the
/// deposition puts lithium in metal at 0 V rather than in the graphite. And the last value
/// returned is what each outlet carried, `(deposited, oxidised)` \[A·s\]: the pack reports the
/// oxidation's in `i_rejected_a` and bills the deposit to the plating cost.
#[must_use]
// Eight with `rev`; see `probe_at` for why the list stays flat.
#[allow(clippy::too_many_arguments)]
pub(crate) fn advance(
    s: &mut SpmState,
    spm: &SpmParams,
    rev: &ReversalParams,
    i: f64,
    dt: f64,
    eff_r0_factor: f64,
    eff_capacity_ah: f64,
    v_node: f64,
) -> (EventFlags, f64, f64, (f64, f64), f64, (f64, f64)) {
    let moves = !dt.is_nan() && dt > 0.0;
    // The heat terms read the kinetics, so they need the real resistance factor; the
    // diffusion below does not, which is the note on its own `Working`.
    let wk = working_at(s, spm, eff_r0_factor, eff_capacity_ah);
    // What the particles carry, what goes down the reversal ramp, and past full what each
    // outlet takes — the same division [`probe_at`] read the curve with. The plain division
    // everywhere inside the window.
    let (div, d_end) = if moves {
        let ends = step_ends(s, spm, &wk, dt);
        let edge = if reads_discharge_edge(s, i) {
            discharge_edge(&wk, s, ends, dt)
        } else {
            f64::INFINITY
        };
        let (i_p, d) = split(&wk, s, edge, i, dt);
        let p0 = half(
            &wk,
            ends.1.at(wk.j_pos(i_p)),
            s.c_pos.len(),
            &wk.pos,
            wk.j_pos(i_p),
            -i / wk.pos.g.area_m2,
        );
        let edges = needed_charge_edges(&wk, s, ends, i_p, dt);
        (divide(&wk, s, ends.1, edges, i_p, i - i_p, p0, dt), d)
    } else {
        (stored_division(s, i), s.soc_deficit)
    };
    let outlets = div.outlets();
    let d_start = s.soc_deficit;
    let start = if moves {
        (
            energy_voltage(&wk, s),
            voltage_held(&wk, s, &div, i) - reversal_drop(&wk, rev, d_start),
        )
    } else {
        (0.0, 0.0)
    };
    // The step-mean path's own start: the equilibrium voltage at the cell's temperature and
    // the bulk stoichiometries the reversible mean integrates from. Read only where a
    // coefficient exists, or where an outlet's heat needs the bulk; elsewhere
    // `equilibrium_voltage` IS `energy_voltage`'s arithmetic.
    let entropic = has_entropic(wk.neg.p) || has_entropic(wk.pos.p);
    let bulk = |s: &SpmState| {
        (
            mean_concentration(&s.c_neg) / spm.negative.c_max_mol_per_m3,
            mean_concentration(&s.c_pos) / spm.positive.c_max_mol_per_m3,
        )
    };
    let (u_start_t, bulk_start) = if moves && entropic {
        (equilibrium_voltage(&wk, s), bulk(s))
    } else if moves && outlets {
        (start.0, bulk(s))
    } else {
        (start.0, (0.0, 0.0))
    };
    // The resistance factor is passed as `1.0` and it is not a placeholder: it
    // reaches only `m_ref` and `r_contact`, and diffusion uses neither. Handing the
    // real factor in would change nothing and would suggest, falsely, that
    // resistance growth slows transport.
    let w = Working::new(spm, s.temp_k, 1.0, eff_capacity_ah);
    diffuse(
        &mut s.c_neg,
        spm.negative.particle_radius_m,
        w.neg.d_s,
        w.j_neg(div.i_n),
        dt,
    );
    diffuse(
        &mut s.c_pos,
        spm.positive.particle_radius_m,
        w.pos.d_s,
        w.j_pos(div.i_pp),
        dt,
    );
    if dt > 0.0 {
        s.i_last = i;
        s.i_reversal_last = i - div.i_p;
        s.i_deposit_last = div.i_dep;
        s.i_oxidise_last = div.i_ox;
    }
    if moves {
        s.soc_deficit = d_end;
        s.metal_mol = div.metal_end_mol;
        if div.i_ox != 0.0 {
            s.oxidised_mol -= div.i_ox * w.kappa * dt / FARADAY_C_PER_MOL;
        }
    }
    let raw = raw_soc(s, spm);
    let mut flags = EventFlags::empty();
    // The flag rises when the readout runs past its window, as it always has — a cell does
    // that 0.4–0.8 A·h before its particles are full, and the owner kept that warning
    // (2026-11-15) — and on any step an outlet carried charge, which the electrolyte's
    // oxidation can do by potential before the readout is past full
    // (`docs/plans/phase-13-past-full.md`).
    if raw > 1.0 || div.i_dep < 0.0 || div.i_ox < 0.0 {
        flags |= EventFlags::SOC_CLAMPED_HIGH;
    } else if raw < 0.0 || s.soc_deficit > 0.0 {
        flags |= EventFlags::SOC_CLAMPED_LOW;
    }
    if div.i_dep < 0.0 {
        flags |= EventFlags::PLATING_RISK;
    }
    // What the outlets carried \[A·s, discharge-positive\]: the pack reports the oxidation's as
    // charge passed and not stored, and bills the deposition's to the cell's plating cost.
    let outlet_as = if moves {
        (div.i_dep * dt, div.i_ox * dt)
    } else {
        (0.0, 0.0)
    };
    if !moves {
        return (flags, 0.0, 0.0, (0.0, 0.0), 0.0, outlet_as);
    }
    let (u_start, v_start) = start;
    if !surfaces_in_range(&wk, s, &div) {
        flags |= EventFlags::SURFACE_OUT_OF_RANGE;
    }
    let u_end = energy_voltage(&wk, s);
    let v_end = voltage_held(&wk, s, &div, i) - reversal_drop(&wk, rev, s.soc_deficit);
    // The reversal channel's share of the heat, `i_d·(OCV_d − U_eq)` at each end: what
    // `i·(U_eq − V)` misbooks when part of the current is not the particles'. Exactly
    // `0.0` with no deficit at either end and no current past the edge.
    let i_d = i - div.i_p;
    let rev_at = |u: f64, d: f64| {
        if i_d == 0.0 {
            0.0
        } else {
            i_d * (reversal_ocv(&wk, rev, d) - u)
        }
    };
    let (rev_start, rev_end) = (rev_at(u_start, d_start), rev_at(u_end, s.soc_deficit));
    // The outlets' share, `−i_ox·U_p + i_dep·U_n` at the bulk: what `i·(U_eq − V)` misbooks
    // once the two particles no longer carry one current. The oxidation's charge leaves the
    // positive's lithium where it was, and the deposition puts lithium in metal at 0 V rather
    // than in the graphite (`docs/plans/phase-13-past-full.md`, "Heat"). `stored` reads the
    // stored-energy potentials, for the instant the ledger closes at; otherwise the cell's
    // own `U(T)`, for the step mean beside the exact reversible term.
    let outlet_w = |(x, y): (f64, f64), stored: bool| {
        let t_ref = spm.t_ref_k;
        let (un, up) = if stored {
            (
                energy_potential(wk.neg.p, x, t_ref),
                energy_potential(wk.pos.p, y, t_ref),
            )
        } else {
            (
                ocp_at(wk.neg.p, x, wk.temp_k, t_ref),
                ocp_at(wk.pos.p, y, wk.temp_k, t_ref),
            )
        };
        let mut q = 0.0;
        if div.i_ox != 0.0 {
            q -= div.i_ox * up;
        }
        if div.i_dep != 0.0 {
            q += div.i_dep * un;
        }
        q
    };
    let carried = div.i_dep != 0.0 || div.i_ox != 0.0;
    let bulk_end = if entropic || carried {
        bulk(s)
    } else {
        (0.0, 0.0)
    };
    let (out_end, out_mean) = if carried {
        (
            outlet_w(bulk_end, true),
            0.5 * (outlet_w(bulk_start, !entropic) + outlet_w(bulk_end, !entropic)),
        )
    } else {
        (0.0, 0.0)
    };
    // What the pack's estimate already holds, and so what each correction takes back out.
    let estimate = u_start - v_node;
    let at_end = u_end - v_end;
    if !entropic {
        let rev_mean = 0.5 * (rev_start + rev_end);
        return (
            flags,
            at_end - estimate,
            0.5 * ((u_start - v_start) + at_end) - estimate,
            if carried {
                (rev_end + out_end, rev_mean + out_mean)
            } else {
                (rev_end, rev_mean)
            },
            0.0,
            outlet_as,
        );
    }
    // With an entropy coefficient the step mean splits: the irreversible part on the same
    // trapezoid, but of `U(T) − V`, and the reversible part exactly, from the bulk path.
    // The end instant above keeps the stored-energy form, which closes the ledger there.
    let u_end_t = equilibrium_voltage(&wk, s);
    let rev_mean = 0.5 * (rev_at(u_start_t, d_start) + rev_at(u_end_t, s.soc_deficit));
    let reversible = if div.i_n == div.i_pp {
        entropic_mean_w(
            wk.neg.p,
            wk.pos.p,
            s.temp_k,
            div.i_n,
            (bulk_start.0, bulk_end.0),
            (bulk_start.1, bulk_end.1),
        )
    } else {
        // Each particle's reversible heat at its own current, `−T·(i_pp·c̄_p − i_n·c̄_n)`;
        // the outlets' reactions are taken to carry none.
        -s.temp_k
            * (div.i_pp * entropic_mean(wk.pos.p, bulk_start.1, bulk_end.1)
                - div.i_n * entropic_mean(wk.neg.p, bulk_start.0, bulk_end.0))
    };
    (
        flags,
        at_end - estimate,
        0.5 * ((u_start_t - v_start) + (u_end_t - v_end)) - estimate,
        if carried {
            (rev_end + out_end, rev_mean + out_mean)
        } else {
            (rev_end, rev_mean)
        },
        reversible,
        outlet_as,
    )
}
