//! The battery pack — the one public simulation entry point.
//!
//! Per the design contract, the pack is the first-class citizen and a single cell
//! is the degenerate `1S1P` pack; there is no separate cell API. Phase 1
//! implements general series/parallel topology behind this same API, with the
//! closed-form group solve where imbalance physics emerge.
//!
//! # Electrical solve (closed form, no iteration)
//! Over one step every cell is a fixed linear Thévenin source `E_k = OCV − Σ V_rc`
//! behind `R_k = R0·r0_factor` (evaluated from start-of-step state). A **parallel
//! group** carrying group current `I_g` has one shared node voltage
//! `V = (Σ E_k/R_k − I_g)/(Σ 1/R_k)`, and each cell then carries
//! `I_k = (E_k − V)/R_k` — so a low-resistance or high-SOC cell naturally takes
//! more load, and mismatched cells at rest circulate current. Each parallel group
//! aggregates to its own Thévenin `(E_g, R_g)`; **series** groups share one current
//! and their node voltages sum, so the whole pack aggregates to one Thévenin
//! `(E_pack, R_pack)` against which the demand is solved in closed form (see
//! [`solve_current`]).
//!
//! # The source is the cell's *end-of-step* line
//! On an equivalent-circuit pack and a `dt > 0` step, `(E_k, R_k)` above is not the
//! start-of-step source but where that cell's terminal voltage will be at the **end** of
//! the step under a current held across it: the RC pairs relax or charge by their exact
//! exponential, and the charge the step moves slides the cell down its OCV segment
//! (`crate::ecm::step_source_shift`). Solving the demand and the split against that line
//! is backward Euler on every coupling the cells have through their node. Against the
//! start-of-step line it was explicit Euler, and a parallel group or a voltage hold
//! over-corrected from a few hundred seconds of `dt` up — to 11 000 K at an hour. See
//! `docs/plans/end-of-step-split.md`. A zero-length step still solves the start-of-step
//! line, which is what a probe is for.

use rand_chacha::ChaCha8Rng;
use rand_core::SeedableRng;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::aging::{Aging, AgingConfig, CalendarModel, CellAging, FadeParams, PlatingModel};
use crate::bms::{Bms, BmsConfig};
use crate::chem::ChemistryParams;
use crate::dfn;
use crate::ecm::{power_past_reach, rc_decays, solve_current, CellModel};
use crate::ensemble;
use crate::faults::{Fault, FaultError, FaultState, SensorFaultKind, SensorId};
use crate::flags::EventFlags;
use crate::noise::standard_normal_pair;
use crate::plating::plating_risk;
use crate::runaway::{is_vented, reaction_power, CellRunaway};
use crate::spm;
use crate::thermal::{advance_temperatures, ThermalConfig, ThermalStep};
use crate::{Demand, Env, Telemetry};

/// Current snapshot schema version. Bumped whenever [`Pack`]'s serialized layout
/// changes (see `CLAUDE.md`).
///
/// v2 (Phase 1): the single `cell: CellModel` became `groups: Vec<ParallelGroup>`
/// of per-cell `Cell`s, and config gained `scatter`. No migration ships because
/// Phase 0 had no `snapshot()` method, so no v1 snapshots can exist. Note that
/// under a self-describing-by-order format like bincode a *structural* change is
/// caught at deserialization before [`Pack::restore`]'s version check runs; the
/// version field's job is to guard future *semantic* changes to an unchanged
/// layout.
///
/// v3 (Phase 2, thermal): `Pack` gained `thermal: ThermalConfig` and
/// `ChemistryParams` gained `thermal: ThermalParams` plus the optional
/// `ocv.docv_dt_v_per_k` column, all of which sit inside the snapshot. Cell
/// temperature was already part of `EcmState`, so no *per-cell* layout changed.
///
/// Note what actually rejects a v2 snapshot here: the layout change, at
/// deserialization, exactly as the v2 note above describes. The version check never
/// sees those bytes. The bump is still correct — adapters gate on `Snapshot::version`,
/// and a tolerant format (or a future migration path) would otherwise accept the blob
/// and silently produce an isothermal pack — but this bump is not what makes v2
/// unloadable, and no test could pin it as such.
///
/// v4 (Phase 2, BMS): `Pack` gained `bms: Option<Bms>`, which carries the SOC
/// estimate, the rest timer, and the last [`crate::bms::SensorFrame`]. The frame is
/// serialized rather than recomputed on restore, and has to be: the loaded group
/// voltages in it depend on a current that is not stored, and its noise draw has
/// already advanced the RNG. Same caveat as v3 about what actually rejects an older
/// blob.
///
/// v5 (Phase 2, protection + balancing): `BmsConfig` gained `protection` and
/// `balancing`, and `Bms` gained the latched `contactor_open`. This bump covers
/// **two** slices: the protection slice changed the layout and failed to bump, and
/// this note is the correction rather than a silent renumbering. No v4 snapshot has
/// ever existed outside a single test process, so nothing needs migrating — but the
/// rule is one bump per layout-changing slice, and it was missed once.
///
/// v6 (Phase 3, aging): `Pack` gained `aging: Option<Aging>` (config plus the
/// sub-clock accumulator), every `Cell` gained a `CellAging` block,
/// and `ChemistryParams` gained the optional `aging` coefficients. This bump is also
/// **semantic**, which is the case the version field exists for: `Telemetry::soc_true`
/// now divides by capacity that folds in `soh_capacity`, so on an aged pack the same
/// stored state reports a different SOC than a v5 build would have. Same caveat as v3
/// about what actually rejects an older blob.
///
/// v7 (Phase 3, faults): `Pack` gained `faults: FaultState` (the timestamped queue
/// plus the pack-level effects — external short conductance and sensor corruptions),
/// and every `Cell` gained `shunt_g`, the internal-short leakage conductance. Both
/// are genuine state: the queue is what has *not* happened yet, and a fired fault's
/// effect has no other home. Same caveat as v3 about what actually rejects an older
/// blob.
///
/// v8 (Phase 3, plating): `ChemistryParams` gained the optional `safety` coefficients
/// (`[safety]`, previously parsed and discarded), and every cell's `CellAging` gained
/// `q_plating` and `ah_plating_since_tick`. Both cell fields are genuine state: the
/// first is fade already suffered, the second is throughput not yet charged for, and
/// dropping either across a snapshot would let a client wash out damage by saving and
/// reloading. Same caveat as v3 about what actually rejects an older blob.
///
/// v9 (Phase 3, runaway): `SafetyParams` gained `runaway_power_w_at_onset` and
/// `runaway_ea_j_per_mol`, and every `Cell` gained `runaway: CellRunaway` — the
/// unreleased half of its exothermic budget plus its vent latch. Both cell fields are
/// genuine state and neither is recoverable from anything else: a cell that has
/// already burned half its budget cannot burn it again, and a vented cell stays
/// vented. Same caveat as v3 about what actually rejects an older blob.
///
/// v10 (Phase 6, the SPM cell): [`CellModel`] gained a third variant,
/// [`CellModel::Spm`], carrying two concentration profiles, a temperature and the
/// current its Thévenin tangent is taken at.
///
/// **This is the first bump whose version field does the work it was written for,
/// and the caveat repeated at v3 through v9 does not apply to it.** Adding a
/// variant to an externally-tagged enum does not change how the *existing* variants
/// serialize, and the chemistry's `[spm]` section is optional, so a v9 blob is still
/// structurally deserializable at v10 — the `snapshot.version != SNAPSHOT_VERSION`
/// check in [`Pack::restore`] is the only thing that rejects it. Every earlier note
/// says no test could pin that distinction; at v10 one can, and
/// `snapshot_version.rs` ships it: the *same* blob is asserted to be rejected at
/// `version: 9` and to restore at `version: 10`, which is what separates "the
/// version field rejected it" from "deserialization rejected it".
///
/// **v10 unmoved (Phase 7, slice A), and the reason is worth stating because the
/// snapshot visibly grew.** [`crate::ChemistryParams`] gained an optional `dfn`
/// section, and the chemistry is serialized *inside* the snapshot, so every blob this
/// engine writes is now 11 bytes longer — `,"dfn":null` — including for chemistries
/// that have no such section and for packs that could never use one. That is a change
/// to the bytes but **not** to the layout in the sense `CLAUDE.md`'s bump rule is
/// about: the field is `#[serde(default)]`, so a blob written before it restores
/// unchanged, and serde ignores the unknown key in the other direction, so both
/// directions round-trip at the same version. The same argument the `[spm]` section
/// was added under one phase earlier. The phase's one bump is budgeted for slice B,
/// where `CellModel` gains its fourth variant and the compatibility argument genuinely
/// fails.
///
/// v11 (Phase 7 slice B, the DFN cell): [`CellModel`] gained its fourth variant,
/// [`CellModel::Dfn`], carrying an electrolyte field, one radial profile per electrode
/// node, a temperature, the current its tangent was taken at, **and the Newton
/// warm-start vector**.
///
/// The compatibility argument the `[dfn]` section was added under — new optional field,
/// `#[serde(default)]`, round-trips both ways at the same version — does **not** extend
/// to this, and the difference is worth stating because slice A's note above is the
/// tempting precedent. A v10 blob remains structurally deserializable at v11 for exactly
/// the reason a v9 blob did at v10 (adding a variant to an externally-tagged enum leaves
/// the existing variants' bytes alone), so the version check is again the only thing
/// standing between a v10 snapshot and a build whose semantics it was not written for.
/// `snapshot_version.rs` pins that: the same bytes are rejected at `version: 10` and
/// restore at `version: 11`.
///
/// The warm-start vector is the part that makes this a *semantic* bump as well as a
/// structural one. It is state, not a cache — a Newton that stops at a tolerance lands
/// where it started from — so a snapshot without it does not merely restore more slowly,
/// it continues a different trajectory. See [`crate::dfn::DfnState::u`].
///
/// v12 (protection hysteresis): [`crate::bms::ProtectionConfig`] gained two release
/// bands and [`Bms`] gained one held-rung bool per soft rung.
///
/// **Why it is a semantic bump.** A v11 pack ran with bare comparators — a band of
/// zero. The new bands do not default to zero, they default to the values that stop the
/// limit cycle, so restoring a v11 pack here would silently continue a different
/// trajectory. That is the same "it is state, not a cache" argument the warm-start
/// vector made one version earlier, reached from the other direction: here it is the
/// *config* that changed meaning, not the state. The held-rung bools do default to the
/// correct v11 reading ("nothing held"), so they are not what forces the bump.
///
/// **The structural-validity argument is narrower than v10's and v11's, and the
/// difference matters.** Those two could say a stale blob was still deserializable
/// whatever it contained. This one cannot: `bincode` writes struct fields positionally
/// with no framing, so `#[serde(default)]` buys nothing there, and a v11 blob carrying
/// `bms: Some(..)` is six values short of what v12 reads. Such a blob fails at
/// *deserialization*, which is the pre-v10 situation the version check was written to
/// improve on. It is only for `bms: None` — where none of the new fields is emitted at
/// all — that the bytes stay valid and the version field is what refuses them, and that
/// is the case `snapshot_version.rs` pins. Under a self-describing format (the JSON the
/// server uses) the defaults do apply and the wider claim holds. See
/// `docs/plans/protection-chatter.md`.
///
/// v13 (balancing hysteresis): [`crate::bms::BalancingConfig`] gained a release band and
/// [`Bms`] gained one held-switch bool per group.
///
/// **Semantic, and for the same reason v12 was:** a v12 pack ran its bleed switches off
/// a bare comparator, the new band does not default to zero, so a restored v12 pack
/// would continue a different trajectory. The held bools again default to the correct
/// v12 reading — but only *nominally*: `Bms::new` seeds them from the initial frame, so
/// "nothing held" is the right reading for a v12 blob and the wrong one for a pack built
/// fresh above the threshold. That is a second reason they cannot carry the bump alone.
///
/// **The structural argument is re-derived, not inherited, and it lands where v12's
/// did.** The field set is different — `BalancingConfig` goes from two `f64`s to three
/// and `Bms` gains a `Vec<bool>` — but the mechanism is the same: `bincode` is
/// positional, so a v12 blob with `bms: Some(..)` is short by a scalar and a sequence
/// and fails at *deserialization*, not at the version check. Only `bms: None` leaves the
/// bytes valid with the version field as the thing that refuses them, and that is again
/// the case `snapshot_version.rs` pins. `#[serde(default)]` on the two new fields buys
/// TOML scenario back-compat and the self-describing JSON path, and buys `bincode`
/// nothing. See `docs/plans/balancing-chatter.md`.
///
/// v14 (the reversal branch): [`crate::EcmState`] gained `soc_deficit`, and
/// [`crate::ChemistryParams`] gained a required `[reversal]` section — and the chemistry
/// is serialized *inside* the snapshot, so both halves of this bump are in the bytes.
///
/// **Semantic, and this one is not an argument about defaults.** The previous three
/// bumps each turned on a *behaviour* whose config defaulted to zero; here the state
/// itself is new and unrecoverable. `soc_deficit` records how far past empty a cell was
/// driven, and everything about what the cell does next — the voltage it sources, the
/// charge it must repay before its SOC rises again — is read off it. A v13 blob has no
/// such record for a cell it left sitting on `soc == 0.0`, and `#[serde(default)]` fills
/// in `0.0`, which is the reading for a cell that stopped *exactly* at empty and the
/// wrong one for every cell that went past. Restoring one would continue a trajectory
/// with the fabricated energy back in it — the defect this version exists to remove.
///
/// **The structural argument is weaker than v10's through v13's, and saying so is the
/// point.** Those bumps could each name a configuration whose bytes stayed valid, so that
/// the version field was demonstrably the thing doing the refusing. This one cannot:
/// `ChemistryParams::reversal` is required and carries no `#[serde(default)]` — because
/// the only default available would be an unlabeled physical constant — and the chemistry
/// is inside every snapshot whatever cell model the pack runs. So a v13 blob fails at
/// *deserialization* first, in every configuration, self-describing format or not, and
/// the version check is belt to that braces. `snapshot_version.rs` pins the version
/// check against a **re-serialized** blob rather than a stale one, which is what
/// separates "the version field rejected it" from "deserialization rejected it" when the
/// stale bytes can no longer be parsed at all. See `docs/plans/low-clamp-reversal.md`.
///
/// v15 (over-discharge damage): [`crate::aging::CellAging`] gained `q_reversal` and
/// `ah_reversed_since_tick`, and [`crate::ReversalParams`] gained a required
/// `fade_per_ah`.
///
/// **Structural, and this one does not pretend otherwise.** v14's argument was that its
/// new state was unrecoverable — `soc_deficit` defaulting to zero is the wrong reading
/// for every cell that went past empty, and restoring one would put the fabricated energy
/// back. Nothing here is like that. Both new accumulators default to the *correct* v14
/// reading, because a v14 pack accrued no reversal damage: there was none to accrue. The
/// state half of this bump would restore honestly, and saying so is cheaper than
/// inventing a semantic story for it.
///
/// What forces the bump is the layout rule in `CLAUDE.md`, and what makes the version
/// check belt-to-braces is the same deserialization argument v14 made:
/// `ReversalParams::fade_per_ah` is required and carries no `#[serde(default)]` — the
/// value it would otherwise supply is "over-discharge is free", the defect this version
/// removes — and the chemistry is serialized inside every snapshot, so a v14 blob fails
/// at *deserialization* first in every configuration. `snapshot_version.rs` therefore
/// pins this the way it pinned v14: against a re-serialized blob, which is what separates
/// "the version field rejected it" from "deserialization rejected it" when the stale bytes
/// can no longer be parsed at all. See `docs/plans/reversal-damage.md`.
///
/// v16 (`v_rc` inlined): [`crate::EcmState::v_rc`] became `[f64; 2]`, from a `Vec<f64>` of
/// one or two entries. A one-pair cell therefore serializes as `[x, 0.0]` where it used to
/// serialize as `[x]`.
///
/// **Structural, and like v15 it does not pretend otherwise.** No state is new and none is
/// lost: the second slot on a one-pair cell is a permanent zero that no code path writes,
/// so a v15 pack's physics is representable here exactly and a restore that *did* happen
/// would continue the same trajectory. Nothing about the cell's behaviour changed — the
/// goldens are bit-identical across this bump, which is the check that says so. What forces
/// the version is the layout rule in `CLAUDE.md` and nothing grander.
///
/// **What is unusual is what a stale blob does, and it runs the opposite way to v14's and
/// v15's.** Those two could not produce a structurally-valid stale blob at all: a required
/// chemistry field with no `#[serde(default)]` meant a v13 or v14 snapshot failed at
/// *deserialization*, loudly, before the version check ever saw it. Here the stale blob is
/// valid. `bincode` writes a sequence as a `u64` length followed by its elements, so a
/// one-pair `v_rc` was `[1u64][x]` — sixteen bytes, exactly what `[f64; 2]` reads. A v15
/// field parses at v16 into a subnormal `5e-324` where the length was, with the real
/// overpotential slid one slot along. **It is quiet, and the version check is the only
/// thing that stops it.** That is the v10/v11 situation restored after five bumps, and
/// sharper than either, because those two would have restored into a *working* pack whose
/// semantics had moved, and this one would restore into arithmetic on a length prefix.
///
/// `snapshot_version.rs` pins both halves, and pins them at different scopes on purpose.
/// The pair test — the same bytes rejected at 15 and restoring at 16 — proves the check is
/// wired and decides on the outer tag alone. A second test proves the reinterpretation at
/// the level of the *field*, because that is the level at which it can be demonstrated:
/// fabricating a whole v15 snapshot would mean inserting a length prefix at every cell's
/// `v_rc` offset, and there is no non-guessing way to locate those. **So the claim made
/// here is that silent reinterpretation is available, not that a particular whole v15 blob
/// exhibits it.** The two-pair case is loud rather than quiet — twenty-four bytes against
/// sixteen read desynchronises everything after — but every chemistry this repo ships has
/// one pair.
///
/// This bump moves alone: `v_rc` reaches no client, since [`CellView`] exposes the *sum*
/// as `overpotential_v`, so `sim_server::API_VERSION` and `sim-wasm`'s own constant stay
/// put. See `docs/plans/cell-size.md`.
///
/// v17 (the diffusion overpotential): [`crate::EcmState`] gained `depletion`, and
/// [`crate::ChemistryParams`] gained an optional `[diffusion]` section — and the chemistry
/// is serialized *inside* the snapshot, so both halves of this bump are in the bytes.
///
/// **Semantic, and it is v14's argument rather than v15's.** `depletion` is a filtered
/// history of the current the cell has been carrying, and nothing else in the snapshot
/// records it. `#[serde(default)]` supplies `0.0`, which is the right reading for a pack
/// that has been resting and the wrong one for a pack saved under load: the overpotential
/// it was about to pay is the capacity a hard discharge costs, so a v16 blob restored
/// mid-discharge would continue a trajectory that delivers more than the one it was saved
/// from. That is unrecoverable state, not a cache, exactly as `soc_deficit` was at v14.
///
/// **The structural argument is v14's and v15's too, and for once it is the *weaker* half
/// that is reassuring.** `bincode` writes struct fields positionally with no framing, so a
/// v16 blob is one `f64` short of what v17 reads at every cell and fails at
/// *deserialization*, loudly, in every configuration — the version check is belt to that
/// braces. `snapshot_version.rs` therefore pins it against a **re-serialized** blob, the
/// way v14 and v15 are pinned, which is what separates "the version field rejected it"
/// from "deserialization rejected it" when the stale bytes cannot be parsed at all. This
/// is deliberately *not* v16's situation, where the stale blob stayed valid and was
/// silently reinterpreted; nothing here can be misread, only refused.
///
/// **What does not move, and it was checked rather than assumed.** No chemistry shipped
/// before this version carries a `[diffusion]` section, and the absence is a *path* —
/// [`crate::ecm::ecm_overpotential_v`] matches on the `Option` and returns `Σ V_rc`
/// unchanged rather than adding a neutral zero — so every LFP and NMC trajectory in the
/// repo is bit-identical across this bump, goldens included. `sim_server::API_VERSION`
/// stays at 2 and `sim-wasm`'s constant at 6: no call signature changes, and
/// [`CellView::overpotential_v`] keeps its name, its units and its meaning. It gains a
/// second contributor, on one chemistry, which is what that field was named to allow.
/// See `docs/plans/diffusion-overpotential.md`.
///
/// v18 (OCV hysteresis, and the temperature correction): [`crate::EcmState`] gained
/// `hysteresis`, and [`crate::ChemistryParams`] gained an optional `[hysteresis]` section
/// and an optional `ocv.t_ref_k`. As at v17 the chemistry is serialized *inside* the
/// snapshot, so every half of this bump is in the bytes.
///
/// **Semantic, and it is a sharper version of v17's argument.** `hysteresis` is a memory
/// of which way the cell was last driven, and `#[serde(default)]` supplies `0.0` — the
/// unpolarized midpoint. v17 could at least say that its default was correct for a rested
/// pack. **This one cannot**, and the reason is the field's defining property: the decay
/// is in charge moved rather than in time, so a cell holds its polarization through an
/// arbitrarily long rest. A charged-and-rested pack restored at `0.0` comes back sourcing
/// `hysteresis.scale_v` below the one that was saved, and diverges on the first step. The
/// case where the default is *most* wrong is exactly the case v14 and v17 could point at
/// as safe.
///
/// **Structurally it is v17's situation again**, and loudly so: `bincode` writes struct
/// fields positionally with no framing, so a v17 blob is one `f64` short at every cell and
/// fails at deserialization before the version check is consulted. Nothing here can be
/// misread the way a v15 blob could be at v16 — only refused. `snapshot_version.rs` pins
/// it against a re-serialized blob for that reason.
///
/// **What does not move, and it is structural on both halves.** No chemistry shipped
/// before this version carries a `[hysteresis]` section *or* an `ocv.t_ref_k` — checked,
/// and for the temperature correction the check is the stronger one, since all five
/// shipped files mention `docv_dt_v_per_k` only in a comment recording its absence. Both
/// absences are *paths*: [`crate::ecm::ecm_overpotential_v`] and
/// [`crate::ecm::advance_cell`] match on the `Option` and never execute the hysteresis
/// term, and [`crate::ecm::open_circuit_v`] matches on `t_ref_k` and returns the bare
/// table lookup. So every ECM, SPM, DFN and lead-acid trajectory in the repo is
/// bit-identical across this bump, goldens included, which is Phase 8's exit criterion 3
/// closing structurally rather than by measurement.
///
/// `sim_server::API_VERSION` and `sim-wasm`'s constant both stay put: no call signature
/// changes and no telemetry field is added — [`CellView::overpotential_v`] gains a third
/// contributor on one chemistry, which is what that field was named to allow, exactly as
/// at v17. See `docs/plans/phase-8-slice-c-hysteresis.md`.
///
/// v19 (the plating gate becomes optional): [`crate::chem::SafetyParams`]'s
/// `t_plating_min_k` and `plating_c_threshold` change type from `f64` to `Option<f64>`, and
/// the chemistry is serialized *inside* the snapshot, so the change is in the bytes.
///
/// **What it buys.** A chemistry can now say it has **no plating mechanism at all** by
/// omitting the pair, the same way absence says it for `[spm]`, `[dfn]`, `[aging]`,
/// `[diffusion]` and `[hysteresis]`. Before this, `[safety]` could not express it: zeroing
/// the cost fields leaves [`EventFlags::PLATING_RISK`] rising and merely free, and dropping
/// `[safety]` switches thermal runaway off with it, because one `Option` covers both
/// mechanisms. `chemistries/lto_20ah_generic.toml` shipped a labelled one-kelvin sentinel
/// for exactly that reason and no longer needs one. See `docs/plans/plating-absence.md`.
///
/// **Not semantic, and that is the first time this note can say so since v11.** No shipped
/// trajectory moves by a ULP. Three lithium files keep both keys, so `validate` sees
/// `Some(..)` and [`crate::plating::plating_risk`] computes what it computed before; the
/// lead-acid and NiMH files have no `[safety]` at all; and the LTO cell's own predicate was
/// already constant-`false` at every step, because a one-kelvin gate is below every
/// reachable temperature. The bump is paid for the layout alone.
///
/// **Structurally it is a case this file has not had before: the answer depends on the
/// chemistry, and for one of them it depends on the numbers in it.** `bincode` writes an
/// `Option` as a one-byte tag plus payload and writes struct fields positionally, so:
///
/// * A pack whose chemistry has **no `[safety]`** is byte-for-byte unchanged — an absent
///   `Option` is one tag byte whatever is inside it. A genuine v18 blob of such a pack is
///   structurally valid here and the version check is the only thing that refuses it. That
///   is the v10/v11 situation returning after three bumps of "it does not parse at all",
///   and `snapshot_version.rs`'s pair is built on exactly such a fixture, so its retag is
///   the real case rather than a stand-in.
/// * A pack whose chemistry **does** carry `[safety]` has eight raw bytes where a tag is
///   now read, and whether that is loud or quiet depends on the **low mantissa byte of the
///   stale `t_plating_min_k`**. The shipped `273.15` begins `0x66`, which is not a valid
///   tag, so the parse fails. A rounder `273.0` begins `0x00` — a valid `None` — and the
///   section parses into a cell that claims it cannot plate, with every field after the
///   gate slid along. That is v16's quiet hazard, reachable at v19 by a value no shipped
///   file happens to carry.
///
/// Both halves are measured rather than reasoned about, in
/// `snapshot_version.rs::a_v18_shaped_safety_section_does_not_parse_at_v19`. Nothing
/// shipped is at risk either way — the version check refuses every stale blob — but this
/// note deliberately does **not** claim the loud direction that v17's and v18's do.
///
/// `sim_server::API_VERSION` and `sim-wasm`'s constant both stay put: no call signature
/// changes, no telemetry field moves, and the only difference a client can see is a
/// chemistry file that omits two keys.
///
/// v20 (the hysteresis loop stops being one width): [`crate::HysteresisParams`] gains
/// `width_over_soc`, an optional [`crate::HysteresisWidth`] multiplier table over charge
/// state, and the chemistry is serialized inside the snapshot, so the change is in the
/// bytes.
///
/// **What it buys.** A cell whose resting-voltage memory is wider at one end of its range
/// than the other can say so. `chemistries/na_ion_18650_generic.toml` is that cell: its
/// source measures roughly 20 mV of loop above 35 % charge and up to 80 mV below it, and
/// one scalar could express neither shape nor both numbers, so the file shipped the
/// upper-range figure and a note admitting it understated the rest. See
/// `docs/plans/hysteresis-width-over-soc.md`.
///
/// **Semantic for exactly one shipped chemistry, and structural for every other.** The
/// sodium-ion cell's trajectories move wherever a run goes below 35 % charge — that is the
/// point of the bump, and it is argued rather than incidental: a shipped parameter file was
/// contradicting the source it was fitted from. Every other file takes a `match` arm that
/// never multiplies ([`crate::ecm::hysteresis_half_width_v`]'s `None`), so it cannot move by
/// a ULP whether or not it declares `[hysteresis]` — the NiMH cell declares one and is
/// unmoved. Neither of the two guided-path scenarios on the sodium-ion cell moves either:
/// both run between 60 % and 51.67 % charge, where the multiplier is exactly one.
///
/// **The stale-blob loudness is value-dependent again, and for a new reason.** The tag for
/// the new `Option` is written immediately before [`crate::ChemistryParams::aging`], itself
/// an `Option`, so a v19 blob read at v20 offers `aging`'s presence byte where the width
/// table's is expected:
///
/// * A chemistry **with** `[aging]` supplies a `1`, the reader tries to parse two
///   `Vec<f64>` out of aging's leading floats, and the length prefix it finds is absurd —
///   loud.
/// * A chemistry **without** one supplies a `0`, the width reads as absent, and the shift
///   cascades into the fields after it instead. Of the shipped files with `[hysteresis]`,
///   `na_ion_18650_generic` is the first case and `nimh_subc_3ah_generic` the second.
///
/// Measured, not reasoned about, in
/// `snapshot_version.rs::a_v19_shaped_hysteresis_section_does_not_parse_at_v20`. As at v19,
/// nothing shipped is at risk either way, because the version check refuses every stale
/// blob before a field is read.
///
/// `sim_server::API_VERSION` and `sim-wasm`'s constant both stay put once more: no call
/// signature changes, no telemetry field moves, and the only difference a client can see is
/// a chemistry file that carries one more optional sub-table.
///
/// v21 (charge acceptance): [`crate::ChemistryParams`] gains an optional
/// `[charge_acceptance]` section ([`crate::ChargeAcceptanceParams`], one `f64`), and the
/// chemistry is serialized inside the snapshot, so the change is in the bytes.
///
/// **What it buys.** A chemistry can say that its cell stops storing charge *gradually*
/// as it fills - oxygen evolution taking a growing share of the current on a nickel
/// electrode - instead of storing every coulomb until the counter clamps. Above the
/// onset the coulomb count is integrated in closed form and the cell approaches full as
/// an asymptote, so the one-timestep corner `docs/plans/phase-8-slice-c-spike.md`
/// measured at the top of a NiMH charge becomes a dome, and the heat that produces the
/// `-ΔV` fall arrives over the last part of the charge rather than all at once. See
/// `docs/plans/charge-acceptance.md`.
///
/// **Not semantic for any chemistry that does not declare it, structurally.** No per-cell
/// state is added: the accepted share is a function of the charge already stored, so a
/// snapshot restored mid-taper continues exactly. [`crate::ecm::advance_cell`] matches on
/// the `Option` and calls the unchanged [`crate::ecm::coulomb_step`] in the `None` arm, so
/// every trajectory of every file without the section is bit-identical across this bump.
/// The NiMH file declares it, and its overcharge trajectories move - which is the point.
///
/// **The stale-blob hazard is the quiet one, and value-independent this time.** The new
/// `Option`'s tag is written immediately before [`crate::ChemistryParams::aging`], so a v20
/// blob read at v21 offers `aging`'s presence byte where the section's is expected - the
/// same position v20's own note analyses. But the payload is a single bare `f64`, and any
/// eight bytes are a valid `f64`:
///
/// * A chemistry **with** `[aging]` supplies a `1`, the reader takes the first eight bytes
///   of the aging section - `cal_pre_exp` - as the onset, and then reads `aging`'s tag
///   from the first byte of `cal_ea_j_per_mol`. Quiet as far as the section itself goes;
///   whether the slide is caught after that depends on that byte.
/// * A chemistry **without** one supplies a `0`, the section reads as absent, and every
///   field after it slides by one, exactly as at v20.
///
/// Measured in `snapshot_version.rs::a_v20_shaped_chemistry_tail_misparses_at_v21`, which
/// pins the first case parsing *successfully* into an onset of `1.0e4`. That is v16's
/// hazard in its purest form and the reason the version check is load-bearing here: nothing
/// shipped is at risk, because the check refuses every stale blob before a field is read.
///
/// `sim_server::API_VERSION` and `sim-wasm`'s constant both stay put: no call signature
/// changes and no telemetry field moves - [`crate::Telemetry::i_rejected_a`] and
/// [`EventFlags::SOC_CLAMPED_HIGH`] gain a second cause on one chemistry, which is what
/// both were named to allow.
///
/// v22 (the single-particle cell goes past empty): [`crate::SpmState`] gains
/// `soc_deficit` and `i_reversal_last`, two `f64`s appended after `i_last`. The particle no
/// longer carries current its surface or its bulk cannot give: past either edge the rest
/// goes down the chemistry's `[reversal]` ramp into a deficit, which a charge repays first
/// and the particle's own lithium repays when its surface has room. See
/// `docs/plans/porous-reversal.md`.
///
/// **Semantic only for a single-particle cell driven past its edge**, structurally: inside
/// both windows the split hands the particles the whole current and the deficit stays
/// exactly `0.0`, so every trajectory that never reaches an edge is bit-identical (276 of
/// 276 in-window fingerprints, and every zero-length read). Equivalent-circuit and `Dfn`
/// cells are untouched; the `Dfn` gets the same treatment in a later bump.
///
/// **The stale-blob hazard is the quiet one, and structural.** The two new fields close the
/// boxed state, and in a `Cell` the next bytes are `capacity_factor` and `r0_factor`, two
/// bare `f64`s. So a v21 single-particle cell read at v22 takes its own capacity factor as
/// its deficit and its resistance factor as the reversal's share of its last current — a
/// cell restored about 100 % over-drained — and the slide continues from there. Measured at
/// the field in `snapshot_version.rs::a_v21_shaped_spm_state_misparses_at_v22`. An
/// equivalent-circuit pack, which is this file's version fixture, is byte-for-byte
/// unchanged, so for it the version field is the only thing that refuses a v21 blob.
///
/// `sim_server::API_VERSION` and `sim-wasm`'s constant both stay put: no call signature
/// changes and no telemetry field moves. [`crate::CellView::soc_deficit`] keeps its name and
/// type and gains values on a second cell model, and the browser page relabels its row
/// `over-drained`, because on that model the deficit can coexist with charge still inside.
///
/// v23 (the `Dfn` goes past empty): [`crate::DfnState`] gains `soc_deficit`, one `f64`
/// appended after `tangent`. Past the current that takes its bulk to the chemistry's empty
/// the solid carries no more, the rest goes down the `[reversal]` ramp, and the curve keeps
/// falling by the electrodes' kinetics at empty. Bulk edge only: the `Dfn` has no closed-form
/// surface edge, and the region where its solve fails mid-discharge is the electrolyte's
/// limit, not empty. See `docs/plans/porous-reversal.md`.
///
/// **Semantic only for a `Dfn` driven past empty**: 138 of 138 in-window fingerprints and
/// every zero-length read are bit-identical. **The stale-blob hazard is v22's**: the new field
/// closes the boxed state, so a v22 `Dfn` cell read at v23 takes its `capacity_factor` as its
/// deficit. Measured in `snapshot_version.rs::a_v22_shaped_dfn_state_misparses_at_v23`.
/// `sim_server::API_VERSION` and `sim-wasm`'s constant stay put, for v22's reason.
///
/// v24 (a model-based estimator): [`crate::bms::BmsConfig`] gains `estimator`, an enum
/// whose default is today's coulomb counter, and [`Bms`] gains the filter's state, an
/// `Option` that is `None` under that default. See `docs/plans/model-based-estimator.md`.
///
/// **Structural for every pack with a BMS, semantic for none written before it.** A v23
/// pack ran the coulomb counter, which is what both new fields read as, so nothing a v23
/// blob meant has changed — but `bincode` is positional, and a v23 blob with
/// `bms: Some(..)` is a variant tag and an option tag short. What it then does is
/// **value-dependent**, which is why the version field has to refuse it: the reader takes
/// the low four bytes of the estimate after the config as the estimator's variant, so an
/// estimate of 0.6 is an unknown variant and fails loudly, and an estimate of exactly 0.5 —
/// whose low four bytes are zero — reads as the coulomb counter and parses on, four bytes
/// out of step. Measured at the field in
/// `snapshot_version.rs::a_v23_shaped_bms_config_parses_or_not_by_its_next_value`. A pack
/// without a BMS is byte-for-byte unchanged, so for it the version field is all there is.
/// `sim_server::API_VERSION` and `sim-wasm`'s constant stay put: no call signature changes
/// and no telemetry field moves.
///
/// v25 (the many-particle cell, Phase 9 slice B): [`crate::chem::ElectrodeParams`] gains
/// `regular_solution`, an `Option` appended after `ocp`; [`CellModel`] gains
/// `SpmEnsemble(Box<EnsembleState>)` and [`CellModelConfig`] gains `SpmEnsemble`, each as
/// its last variant. See `docs/plans/phase-9-slice-b-ensemble.md`.
///
/// **Structural for every pack on a chemistry with an `[spm]` section, semantic for none
/// written before it**: whatever model runs it, the chemistry is in the snapshot, and each
/// of its electrodes now closes on a one-byte tag a v24 writer did not write. Nothing a v24
/// blob meant has changed — no shipped chemistry has the new section, and the new variants
/// close their enums, so no earlier tag moved. A v24 `[spm]` section at v25 **fails, by a
/// route a value chooses**: the reader takes the first byte of the positive particle's
/// radius as the negative electrode's tag. For the shipped LG M50 (5.22e-6, low byte `0xf7`)
/// that is not a tag and the read fails there; a radius with a zero low byte reads as
/// `None`, and the electrode read one byte out of step fails at its potential table, whose
/// length comes out near `2^57`. Written expecting that second route to parse quietly;
/// measured, it does not. At the field in
/// `snapshot_version.rs::a_v24_shaped_spm_section_fails_by_its_radius_or_its_table_length`. A pack
/// on a chemistry with no `[spm]` section is byte-for-byte unchanged, so for it the version
/// field is all there is. `sim_server::API_VERSION` and `sim-wasm`'s constant stay put: the
/// new model is one more value of a config field the wire already carries, and no telemetry
/// field moves.
///
/// v26 (the SEI film, Phase 10 slice C): [`crate::chem::SpmParams`] gains `sei`, an
/// `Option` appended after `positive`; [`crate::SpmState`] gains `film_thickness_m`, an
/// `Option` appended after `i_reversal_last`; [`AgingConfig`] gains `calendar`, a unit enum
/// appended after `sub_clock_period_s`. See `docs/plans/phase-10-sei.md` (slice C addendum)
/// and, for what a v25 blob does at v26, the `a_v25_shaped_*` tests in `snapshot_version.rs`.
/// `sim_server::API_VERSION` and `sim-wasm`'s constant stay put: the selector is one more
/// field of a config the wire already carries, `serde(default)` so an older client's setup
/// still parses and still means the drawn curve, and no telemetry field moves — the film
/// is read through [`Pack::cell_film`], not through [`CellView`].
///
/// v27 (the SEI film on the `Dfn`, Phase 10 slice D): [`crate::DfnState`] gains
/// `film_thickness_m`, an `Option<Vec<f64>>` appended after `soc_deficit`, one thickness per
/// negative node. See `docs/plans/phase-10-sei.md` (slice D addendum) and, for what a v26
/// blob does at v27, `snapshot_version.rs`. Neither API version moves: the film is still
/// read through [`Pack::cell_film`], and a `Dfn` selecting it is one more value of fields
/// the wire already carries.
///
/// v28 (Phase 11 slice E, `docs/plans/phase-11-fitting.md`): three optional chemistry
/// fields, appended — [`crate::chem::R0Table`] gains `rc_t_ref_k` (the RC pairs follow
/// `R0`'s temperature ratio), [`crate::chem::ElectrodeParams`] gains `entropic` (the entropy
/// coefficient as a table over stoichiometry), and [`crate::chem::DfnParams`] gains
/// `electrolyte_temperature` (Landesfeind 2019's forms). **Unlike the last nine bumps, every
/// snapshot's bytes change**, because every chemistry has an `[r0]` table: a v27 blob at
/// v28 reads the start of its `[[rc]]` count as the new field's `Option` tag and fails
/// there, whatever its model — measured at the field by
/// `snapshot_version.rs::a_v27_shaped_chemistry_fails_at_its_r0_table`. Neither API version
/// moves: no telemetry field changes, and the chemistry on the wire is the TOML a client
/// already sends.
///
/// v29 (lithium plating as a reaction, Phase 12 slice B, `docs/plans/phase-12-plating.md`):
/// [`crate::chem::DfnParams`] gains `plating`, an `Option` appended after
/// `electrolyte_temperature`; [`crate::DfnState`] gains `plating`, an `Option` appended after
/// `film_thickness_m`; [`AgingConfig`] gains `plating`, a unit enum appended after `calendar`.
/// Every aging pack's bytes change, and every `Dfn` pack's twice; what a v28 blob does at v29
/// is measured at the field by the `a_v28_shaped_*` tests in `snapshot_version.rs`. Neither
/// API version moves: the selector is one more field of a config the wire already carries,
/// `serde(default)` so an older client's setup still parses and still means the threshold,
/// and no telemetry field moves — plated lithium is read through [`Pack::cell_plating`].
///
/// v30 (what plating does to a reaction cell, Phase 12 slice C,
/// `docs/plans/phase-12-slice-c-health.md`): [`crate::chem::PlatingParams`] gains
/// `short_hazard_per_dead_ah`, appended after `dead_share`; and on a cell running the reaction
/// the aging accumulator the threshold fed (`ah_plating_since_tick`) now holds **dead**
/// amp-hours, so a v29 snapshot of such a cell restored mid-tick would mix the two meanings.
/// Only a chemistry with `[dfn.plating]` moves a byte; the pair test is
/// `snapshot_version.rs::the_version_field_is_what_rejects_a_v29_snapshot`. Neither API
/// version moves: no telemetry field is added, and the chemistry on the wire is TOML.
///
/// v31 (the `Spm` past full, Phase 13 slice A, `docs/plans/phase-13-past-full.md`):
/// [`crate::chem::SpmParams`] gains `overcharge`, a **required** section appended after `sei`;
/// [`crate::SpmState`] gains `metal_mol`, `oxidised_mol`, `i_deposit_last` and
/// `i_oxidise_last`, appended after `film_thickness_m`. Only a chemistry with `[spm]` and an
/// `Spm` pack move a byte. A v30 `Spm` state at v31 reads the cell's two factors and its
/// health's two multipliers as the new fields — a fresh cell comes back holding a mole of
/// metal, quietly — measured by
/// `snapshot_version.rs::a_v30_shaped_spm_state_reads_the_cells_factors_as_metal`; the pair test
/// was `the_version_field_is_what_rejects_a_v30_snapshot`. Neither API version moves: no
/// telemetry field is added, though `i_rejected_a` is now non-zero on an `Spm` pack whose
/// electrolyte oxidises, as it always was on an equivalent circuit refusing charge.
///
/// v32 (the many-particle cell past full, Phase 13 slice B,
/// `docs/plans/phase-13-slice-b-ensemble.md`): [`crate::EnsembleState`] gains the same four
/// fields, `metal_mol`, `oxidised_mol`, `i_deposit_last` and `i_oxidise_last`, appended after
/// `i_reversal_last`. Only an `SpmEnsemble` pack moves a byte, and a v31 one reads the cell's
/// factors and health as the new fields, as v31 itself did to the `Spm` — measured by
/// `snapshot_version.rs::a_v31_shaped_ensemble_state_reads_the_cells_factors_as_metal`; the pair
/// test was `the_version_field_is_what_rejects_a_v31_snapshot`. Neither API version moves:
/// `i_rejected_a` is now non-zero on such a pack too while its electrolyte oxidises.
///
/// v33 (the `Dfn` past full, Phase 13 slice C, `docs/plans/phase-13-slice-c-dfn.md`):
/// [`crate::DfnState`] gains `metal_mol_m2`, one per negative node, and `oxidised_mol`, appended
/// after `plating`. Only a `Dfn` pack moves a byte; what a v32 one does here is measured by
/// `snapshot_version.rs::a_v32_shaped_dfn_state_fails_at_its_metal`, and the pair test is
/// `the_version_field_is_what_rejects_a_v32_snapshot`. Neither API version moves:
/// [`crate::Telemetry::i_rejected_a`] is now non-zero on such a pack too while its electrolyte
/// oxidises.
pub const SNAPSHOT_VERSION: u32 = 33;

/// Convergence tolerance \[V\] for the pack's nonlinear current solve.
///
/// A pass is converged when every cell's true terminal voltage at the current it was
/// just assigned agrees with the node voltage the solve settled on, to within this —
/// and, on a step of positive length, when the step the next pass would take from that
/// current, priced at the pack's resistance, is within it too. The second half is what
/// says the *demand* is met: the first is measured on the last pass's tangents and is
/// near zero at any current a small step from the last probe
/// (`docs/plans/spm-pack-window.md`).
///
/// **Provenance:** the Phase 6 spike measured a safeguarded solve against exactly this
/// tolerance and reached it in 3 iterations, mean *and* worst, over a 600-step CV hold
/// (`docs/plans/phase-6-porous-electrodes.md`). Tight is the cheap direction here: the
/// residual is the same quantity `spm::heat_w` is handed as `v_terminal`, so the
/// pack's energy balance closes only to about `Σ|i_k|·this·dt`, and loosening it
/// loosens that.
///
/// # Why a constant and not config
/// The plan asked for this in `PackConfig`, reasoning that a snapshotted value cannot
/// silently differ between two runs of one scenario. A constant cannot differ *at
/// all*, which serves that reason strictly better, and it costs no snapshot layout
/// change — slice D is budgeted at no [`SNAPSHOT_VERSION`] bump, and `faults` is the
/// precedent that `#[serde(default)]` does not buy an exemption (it took the v7 bump).
/// Nothing in `scenarios/` or either adapter's setup surface wants to vary it. If some
/// future model needs a looser one, this becomes a config field then, at the cost of
/// the bump it actually requires.
pub const SOLVE_TOL_V: f64 = 1.0e-9;

/// Iteration cap for the pack's nonlinear current solve.
///
/// Reaching it raises [`EventFlags::SOLVE_UNCONVERGED`] and the step proceeds on the
/// last **accepted** iterate — `step` reports, it does not fail. Set well above the
/// spike's measured worst case of 3 so that hitting it means something has genuinely
/// gone wrong (a pathological state) rather than that a hard step needed one pass more
/// than usual. A power past what the cells can give is not such a case: it converges on
/// their maximum-power point and is flagged for the demand it did not meet. Over the
/// porous models' 4860-solve sweep in `docs/plans/spm-pack-window.md` no solve reaches
/// this cap — the most any takes is 22 — so no answer there depends on its value.
pub const SOLVE_ITER_CAP: u32 = 32;

/// How many step lengths the pack solve's damping line-search may try before giving up
/// and taking the smallest of them.
///
/// # What this is for
/// Without it the iteration is plain successive substitution: every pass aggregates the
/// tangents the last pass's probes took and commits to whatever current that predicts.
/// Where a tangent is shallower than the secant it stands in for, the prediction
/// overshoots — and the next pass, taking its tangents further out, overshoots by more.
/// The result is not a slow solve but a runaway one. Measured before this existed, on a
/// 1S1P LG M50 pack at 50 % SOC and `dt = 1 s`:
///
/// | demand | reported current | reported terminal voltage |
/// | ------ | ---------------- | ------------------------- |
/// | `Voltage(-100)` on a DFN | 1.6e101 A | -1.7e95 V |
/// | `Voltage(1e6)` on a DFN | -6.4e105 A | 7.1e99 V |
/// | `Power(1e12)` on an SPM | 3.4e9 A | -1.66 V |
///
/// Each of those raised [`EventFlags::SOLVE_UNCONVERGED`], so the step was never
/// silently wrong — but "approximate" is not what a client can do anything with at 1e95
/// volts, and on a `Dfn` the diverged iterate was also written into the cell's own
/// Newton guess and bricked it (see [`crate::dfn::seed_is_usable`]).
///
/// # Why backtracking rather than a fixed relaxation factor
/// A fixed factor slows every step, including the overwhelming majority that need no
/// help, and it cannot promise anything: a factor small enough for the worst case is
/// still an extrapolation. Requiring each accepted pass to *reduce* the residual is a
/// promise — the sequence of accepted residuals is strictly decreasing, so the iterate
/// cannot run away, and a solve that stalls stops at a bounded current with the flag up
/// rather than at 1e101 A with the flag up. It also costs converging steps nothing:
/// attempts past the accepted one are never made, and the first attempt is the full
/// step.
///
/// # Measured, not chosen
/// Each attempt halves, so the smallest step considered is `2^-(this-1)` of the full
/// pass. Sweeping an LG M50 pack's whole in-window voltage band (81 targets from
/// `v_min` to `v_max`, across five pack states — 1S1P at 2 %, 50 % and 98 % SOC, a
/// scattered 1S3P, and a 4S2P — under both porous-electrode models, so 810 solves) and
/// counting the ones that finish on [`EventFlags::SOLVE_UNCONVERGED`]:
///
/// | attempts | 1 (off) | 4 | 8 | 12 | 13 | **16** | 20 | 24 |
/// | -------- | ------- | - | - | -- | -- | ------ | -- | -- |
/// | unconverged | 55 | 40 | 34 | 12 | 11 | **11** | 13 | 13 |
///
/// The knee sits at 13 — the same place `dfn::DAMPING_ATTEMPTS`'s does, which
/// is worth noting but is not evidence of a shared cause; these are different searches
/// over different residuals. Set just past it.
///
/// **Deeper is not better, and that is the interesting part.** Past 16 the count goes
/// back *up*. A search allowed more halvings can accept a step small enough to be no
/// step at all — it satisfies "reduced the residual" while barely moving the iterate,
/// and the solve then spends its remaining passes creeping and runs
/// [`SOLVE_ITER_CAP`] out. So this constant is bounded on both sides by measurement,
/// and raising it is not a free way to buy robustness.
///
/// # What the search does not fix
/// 11 of those 810 solves still finish unconverged, and all 11 are the one
/// configuration: a scattered 1S3P `Spm` pack asked to hold a voltage on the knee of
/// its own discharge curve, where a small change in voltage needs a large change in
/// current and the inverse problem is ill-conditioned. They are **bounded and flagged**
/// — the worst reports 949 A and 4.207 V, against 2.4e9 A and 7.34 V for the same sweep
/// before this existed — which is the whole of what this constant promises. Closing
/// them wants a bracketed root find on a demand residual, which is a different solve;
/// see `docs/plans/voltage-target-blowup.md` for why that was priced and declined.
///
/// Those counts predate the `Spm`'s end-of-step curve. Re-measured with it
/// (`docs/plans/spm-end-of-step.md`), the `Spm` half of the sweep is 28 of 405 at a 1 s
/// step — targets it cannot reach inside the particle's range, stopped at its edge — and 1
/// of 405 at an hour.
///
/// # What the search is now, and what that leaves of the above
/// The table above was measured when a trial was scored by the split gap alone. A trial is
/// now also scored by the step the next pass would take from it, and once two trials of
/// opposite sign are known the attempts narrow that bracket (regula falsi, Illinois,
/// bisection when it fails to halve) instead of halving toward the last iterate — the
/// bracketed root find the paragraph above calls declined, reached from a different
/// direction: it needs no second solve, because each trial's probes already hold the
/// tangents the next pass would use. Both were built for demands the cells cannot meet,
/// whose landing had depended on [`SOLVE_ITER_CAP`] (`docs/plans/spm-pack-window.md`).
/// The attempt count was not re-swept after either.
const DAMPING_ATTEMPTS: u32 = 16;

/// Per-cell manufacturing scatter: independent Gaussian variation of capacity and
/// ohmic resistance across the cells of a pack.
///
/// Sigmas are **relative** (a fraction of the nominal value: `0.02` = 2 % 1σ).
/// `0` means no scatter. Draws come from the single pack RNG (seeded by
/// [`PackConfig::seed`]) at construction — honouring the "one RNG" rule, this type
/// carries no seed of its own (a deliberate refinement of the `CLAUDE.md` API
/// sketch, which nested the seed here).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Scatter {
    /// Relative 1σ of per-cell capacity, as a fraction of nominal. `0` = uniform.
    pub capacity_sigma: f64,
    /// Relative 1σ of per-cell `R0`, as a fraction of nominal. `0` = uniform.
    pub r0_sigma: f64,
}

impl Default for Scatter {
    fn default() -> Self {
        Self {
            capacity_sigma: 0.0,
            r0_sigma: 0.0,
        }
    }
}

/// Pack topology and initial conditions.
///
/// This doubles as (part of) the scenario file format.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PackConfig {
    /// Number of series elements (groups). Must be ≥ 1.
    pub series: u16,
    /// Number of parallel cells per group. Must be ≥ 1.
    pub parallel: u16,
    /// Initial state of charge for every cell, in \[0, 1\].
    pub initial_soc: f64,
    /// Initial temperature for every cell \[K\].
    pub initial_temp_k: f64,
    /// Seed for the single simulation RNG (part of the snapshot).
    pub seed: u64,
    /// Per-cell manufacturing scatter (defaults to none).
    #[serde(default)]
    pub scatter: Scatter,
    /// Thermal coupling.
    ///
    /// **Omitting this from a scenario file yields an isothermal pack** — not a
    /// thermally-coupled one with default parameters. Silence means the thermal
    /// model is *off*. That default is deliberate (it keeps the goldens testing the
    /// electrical model, see [`ThermalConfig`]), but it does mean a scenario author
    /// who forgets the section gets no diagnostic.
    #[serde(default)]
    pub thermal: ThermalConfig,
    /// Battery management system, or `None` for no BMS at all.
    ///
    /// `None` is a supported and interesting mode, not a broken pack: demands pass
    /// through unclamped, [`Telemetry::soc_bms`] is `None`, and the failure paths a
    /// real BMS exists to prevent become reachable. Contrasting the two is a core
    /// teaching scenario.
    #[serde(default)]
    pub bms: Option<BmsConfig>,
    /// Aging, or `None` for a pack that never wears out.
    ///
    /// `None` is the default and a supported mode — most electrical and thermal
    /// scenarios want health held fixed. When this is `Some`, the chemistry **must**
    /// supply an `[aging]` section or [`Pack::new`] fails: a pack configured to age
    /// against a chemistry that cannot say how would otherwise be silently ageless.
    #[serde(default)]
    pub aging: Option<AgingConfig>,
    /// Which cell model every cell in this pack runs (defaults to the equivalent
    /// circuit).
    ///
    /// Pack-wide: a pack is all-ECM or all-SPM.
    ///
    /// # Mixed packs
    /// Slice C2 wrote that a mixed pack "needs the nonlinear pack solve slice D
    /// brings". Slice D shipped that solve, and the answer turned out to be neither
    /// "supported" nor "a `BuildError`": **a mixed pack is unrepresentable**, because
    /// this is one value for the whole pack and there is nothing for a build check to
    /// reject. The solve itself is already mixed-ready — it iterates per *cell*
    /// tangents and `CellModel::is_linear` is asked per cell — so what is missing is
    /// only the config surface, and adding a per-position table was outside slice D's
    /// scope. Whoever adds it inherits a solve that needs no change and one debug
    /// assertion in `step` that will have to be deleted rather than satisfied.
    #[serde(default)]
    pub cell_model: CellModelConfig,
}

/// Which cell model a pack's cells run.
///
/// The shell count lives here rather than in the chemistry because it is a
/// **cost knob**, not a property of the material: the same chemistry is the same
/// chemistry at 5 shells and at 40, and what changes is how finely the radial
/// concentration gradient is resolved and how much each step costs. It is part of
/// the snapshot layout all the same — it is the length of every concentration
/// vector.
// No `Eq`: [`Self::SpmEnsemble`] carries an `f64`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub enum CellModelConfig {
    /// Equivalent circuit, with the RC-pair count taken from the chemistry's
    /// `[[rc]]` sections. The default, and what every scenario written before
    /// Phase 6 gets by omitting the field.
    #[default]
    Ecm,
    /// Single-particle porous-electrode model. Requires a chemistry with an `[spm]`
    /// section; [`Pack::new`] refuses the combination otherwise rather than
    /// silently falling back.
    Spm {
        /// Radial finite volumes per particle, in
        /// \[[`crate::spm::MIN_SHELLS`], [`crate::spm::MAX_SHELLS`]\].
        shells: usize,
    },
    /// Doyle–Fuller–Newman model. Requires a chemistry with **both** an `[spm]` and a
    /// `[dfn]` section — the electrodes are described by the first and only the
    /// electrolyte by the second — and [`Pack::new`] names whichever is missing.
    ///
    /// # This is not a real-time configuration above a few cells
    /// **≈180 µs per cell per step** at the recommended grid — about **141× an
    /// [`Self::Spm`] step** and three orders of magnitude past an equivalent circuit's.
    /// (Earlier projections of ~30× and ~40 µs are superseded; they priced one residual
    /// evaluation per Newton iteration and costed neither the damping line-search nor the
    /// sensitivity solve.) Quoted per **cell** rather than per step because the pack's
    /// solve takes a topology-dependent number of passes — a scattered parallel group needs
    /// three where a single cell needs two. So 1S1P is a study, 10S10P is ~18 ms per step
    /// and therefore a fast-forward.
    ///
    /// That 180 µs is a *converged* step. Past the end of a hard discharge the Newton
    /// solve runs its cap out and a step costs **23× more**; see
    /// [`crate::dfn::NEWTON_ITER_CAP`] for the measurement and for why it matters to a
    /// client that keeps stepping after a cell is empty.
    ///
    /// Unlike [`Self::Spm`], whose one knob trades accuracy against cost, most of the
    /// expense is in the x-grid — which is the whole point of the model, and so not
    /// somewhere to economise. See [`crate::dfn`] and
    /// `sim-data/benches/dfn_pack_step.rs`.
    ///
    /// # Reaching it from a client
    /// `scenarios/cc_discharge_3c_dfn.toml` selects this variant at the grid the goldens
    /// assert at, and its twin `cc_discharge_3c_spm.toml` differs in exactly this block —
    /// which is what turns "the electrolyte equations buy 2.1 A·h against 4.5" from an
    /// assertion in `dfn_golden.rs` into something a reader can run.
    Dfn {
        /// Radial finite volumes per particle, in
        /// \[[`crate::spm::MIN_SHELLS`], [`crate::spm::MAX_SHELLS`]\]. Shared with
        /// [`Self::Spm`] because it is the same discretisation of the same particle —
        /// a DFN simply has one per x-node instead of one per electrode.
        shells: usize,
        /// Finite volumes across the negative electrode, in
        /// \[[`crate::dfn::MIN_NODES`], [`crate::dfn::MAX_NODES`]\].
        nodes_negative: usize,
        /// Finite volumes across the separator, in the same range.
        nodes_separator: usize,
        /// Finite volumes across the positive electrode, in the same range.
        nodes_positive: usize,
    },
    /// The single-particle model with its **positive** electrode split into `particles`
    /// particles of different sizes sharing one potential — the model an LFP cell's plateau
    /// and rest gap come out of (Phase 9). Requires an `[spm]` section, and is the only model
    /// that reads `[spm.positive.regular_solution]`. See [`crate::ensemble`] and
    /// `docs/plans/phase-9-lfp-ensemble.md`.
    ///
    /// # Cost
    /// One step solves a split among the particles and, for a step longer than
    /// [`crate::ensemble::SUBSTEP_S`], does so once per sub-step. See
    /// `docs/plans/phase-9-slice-b-ensemble.md` for the measured cost per cell.
    ///
    /// # Long steps
    /// The pack's solve brackets each cell's end-of-step curve assuming it falls with
    /// current. On the LFP cell that holds at steps up to 15 min and fails at one hour, so a
    /// pack of these cells in parallel, or under a voltage or power demand, is not guaranteed
    /// its root at steps longer than 15 min. A single string under a current demand brackets
    /// nothing and is unaffected. `docs/plans/phase-9-lfp-ensemble.md` §"Long steps".
    SpmEnsemble {
        /// Radial finite volumes per particle, in
        /// \[[`crate::spm::MIN_SHELLS`], [`crate::spm::MAX_SHELLS`]\]. The same for every
        /// particle and for the negative one.
        shells: usize,
        /// Positive particles, in
        /// \[[`crate::ensemble::MIN_PARTICLES`], [`crate::ensemble::MAX_PARTICLES`]\]. One
        /// particle with a table potential is the single-particle model, bit for bit.
        particles: usize,
        /// Spread of the particle radii: each is `particle_radius_m · exp(σ·z)`, `z`
        /// standard normal, drawn once from the pack's seed. Finite and `>= 0`; `0` gives
        /// every particle the chemistry's radius and draws nothing.
        radius_sigma: f64,
    },
}

/// Reasons [`Pack::new`] can fail.
#[derive(Debug, Error, PartialEq)]
pub enum BuildError {
    /// `series` or `parallel` was zero; a pack needs at least one cell.
    #[error("topology {series}S{parallel}P is invalid: series and parallel must both be ≥ 1")]
    ZeroTopology {
        /// Requested series count.
        series: u16,
        /// Requested parallel count.
        parallel: u16,
    },
    /// `initial_soc` was outside \[0, 1\].
    #[error("initial_soc must be in [0, 1], got {0}")]
    BadInitialSoc(f64),
    /// `initial_temp_k` was not positive.
    #[error("initial_temp_k must be > 0, got {0}")]
    BadInitialTemp(f64),
    /// A [`ThermalConfig::Network`] conductance was negative or not finite.
    #[error("thermal.k_neighbor_w_per_k must be finite and >= 0, got {0}")]
    BadThermalConductance(f64),
    /// A [`BmsConfig`] field was outside its allowed range.
    #[error("bms.{field} is invalid: {reason} (got {value})")]
    BadBmsConfig {
        /// Offending field name.
        field: &'static str,
        /// What was required.
        reason: &'static str,
        /// Offending value.
        value: f64,
    },
    /// A [`BmsConfig::temp_probes`] entry named a cell outside the topology.
    #[error("bms.temp_probes[{index}] = {s}S{p}P is outside a {series}S{parallel}P pack")]
    BadTempProbe {
        /// Index into `temp_probes`.
        index: usize,
        /// Requested series index.
        s: u16,
        /// Requested parallel index.
        p: u16,
        /// Pack series count.
        series: u16,
        /// Pack parallel count.
        parallel: u16,
    },
    /// [`PackConfig::aging`] was set but the chemistry has no `[aging]` section.
    #[error("aging is configured but chemistry '{chem_id}' has no [aging] coefficients")]
    MissingAgingParams {
        /// Identifier of the chemistry that came up short.
        chem_id: String,
    },
    /// [`AgingConfig::sub_clock_period_s`] was negative or not finite.
    #[error("aging.sub_clock_period_s must be finite and >= 0, got {0}")]
    BadAgingPeriod(f64),
    /// [`PackConfig::cell_model`] selected [`CellModelConfig::Spm`] but the
    /// chemistry has no `[spm]` section.
    ///
    /// Names both halves on purpose: a build error that says only "invalid config"
    /// costs whoever hits it an hour, and the fix here is either a different
    /// chemistry or a different model, which the reader cannot choose between
    /// without knowing which chemistry came up short.
    #[error(
        "cell_model is Spm but chemistry '{chem_id}' has no [spm] section \
         (single-particle parameters: half-cell OCPs, particle geometry, transport \
         and kinetics)"
    )]
    MissingSpmParams {
        /// Identifier of the chemistry that came up short.
        chem_id: String,
    },
    /// [`PackConfig::cell_model`] selected [`CellModelConfig::Dfn`] but the chemistry has
    /// no `[dfn]` section.
    ///
    /// A separate error from [`Self::MissingSpmParams`] rather than one covering both,
    /// because a DFN needs the two sections for different things and the fix differs: a
    /// chemistry with `[spm]` and no `[dfn]` describes the electrodes fully and is one
    /// electrolyte block short, while one with neither is not a porous-electrode
    /// parameter set at all. Selecting `Dfn` against a chemistry missing both reports the
    /// `[spm]` one first, since that is the larger gap.
    #[error(
        "cell_model is Dfn but chemistry '{chem_id}' has no [dfn] section \
         (electrolyte parameters: transport fits, transference number, porosities and \
         Bruggeman exponents, separator, solid conductivities)"
    )]
    MissingDfnParams {
        /// Identifier of the chemistry that came up short.
        chem_id: String,
    },
    /// A [`CellModelConfig::Dfn`] node count was outside the supported range.
    #[error("cell_model.nodes_{region} must be in [{min}, {max}], got {nodes}")]
    BadNodeCount {
        /// Which of the three counts: `negative`, `separator` or `positive`.
        region: &'static str,
        /// Requested node count.
        nodes: usize,
        /// Smallest supported count ([`crate::dfn::MIN_NODES`]).
        min: usize,
        /// Largest supported count ([`crate::dfn::MAX_NODES`]).
        max: usize,
    },
    /// [`CellModelConfig::Spm::shells`] was outside the supported range.
    #[error("cell_model.shells must be in [{min}, {max}], got {shells}")]
    BadShellCount {
        /// Requested shell count.
        shells: usize,
        /// Smallest supported count ([`crate::spm::MIN_SHELLS`]).
        min: usize,
        /// Largest supported count ([`crate::spm::MAX_SHELLS`]).
        max: usize,
    },
    /// The chemistry itself failed validation.
    #[error("invalid chemistry: {0}")]
    Chemistry(#[from] crate::chem::ChemistryError),
    /// [`CellModelConfig::SpmEnsemble::particles`] was outside the supported range.
    #[error("cell_model.particles must be in [{min}, {max}], got {particles}")]
    BadParticleCount {
        /// Requested particle count.
        particles: usize,
        /// Smallest supported count ([`crate::ensemble::MIN_PARTICLES`]).
        min: usize,
        /// Largest supported count ([`crate::ensemble::MAX_PARTICLES`]).
        max: usize,
    },
    /// [`CellModelConfig::SpmEnsemble::radius_sigma`] was negative or not finite.
    #[error("cell_model.radius_sigma must be finite and >= 0, got {0}")]
    BadRadiusSigma(f64),
    /// The chemistry's positive electrode has a `[spm.positive.regular_solution]` potential
    /// and the model selected is one that cannot carry it.
    ///
    /// The single-particle and electrolyte models read the table, and one particle on the
    /// two-phase curve gives neither a plateau nor a rest gap. Running either on the table
    /// beside it without saying so would be the quiet fallback `Pack::new` refuses elsewhere.
    #[error(
        "chemistry '{chem_id}' gives its positive electrode a regular-solution potential, \
         which only cell_model SpmEnsemble reads; {model} would run on the table instead"
    )]
    RegularSolutionNeedsEnsemble {
        /// Identifier of the chemistry.
        chem_id: String,
        /// The model that was selected.
        model: &'static str,
    },
    /// [`crate::CalendarModel::Film`] was selected on a cell model that cannot grow the
    /// film. Only the `Spm` and the `Dfn` can: the film takes lithium out of a negative
    /// particle, which the equivalent circuit does not have, and the many-particle cell does
    /// not carry it. Named `FilmNeedsSpm` until the `Dfn` grew one
    /// (`docs/plans/phase-10-sei.md`, slice D).
    #[error("aging.calendar = Film needs cell_model Spm or Dfn; {model} cannot grow the SEI film")]
    FilmUnsupportedModel {
        /// The model that was selected.
        model: &'static str,
    },
    /// [`crate::CalendarModel::Film`] was selected against a chemistry with no `[spm.sei]`
    /// section. Running at zero growth would look exactly like a very stable cell.
    #[error("aging.calendar = Film but chemistry '{chem_id}' has no [spm.sei] section")]
    MissingSeiParams {
        /// Identifier of the chemistry.
        chem_id: String,
    },
    /// [`crate::PlatingModel::Reaction`] was selected on a cell model other than the `Dfn`.
    /// The `Spm` plates nothing on any charge LG's sheet allows, so the constant cannot be
    /// sized on it, and the equivalent circuit and the many-particle cell have no negative
    /// electrode potential to plate at; all three keep the threshold
    /// (`docs/plans/phase-12-plating.md`, owner decision 4).
    #[error("aging.plating = Reaction needs cell_model Dfn; {model} keeps the threshold")]
    PlatingReactionUnsupportedModel {
        /// The model that was selected.
        model: &'static str,
    },
    /// [`crate::PlatingModel::Reaction`] was selected against a chemistry with no
    /// `[dfn.plating]` section. Running at zero rate would look exactly like a cell that
    /// never plates.
    #[error("aging.plating = Reaction but chemistry '{chem_id}' has no [dfn.plating] section")]
    MissingPlatingParams {
        /// Identifier of the chemistry.
        chem_id: String,
    },
}

/// Reasons [`Pack::restore`] can reject a [`Snapshot`].
#[derive(Debug, Error, PartialEq)]
pub enum RestoreError {
    /// The snapshot's schema version is not the one this build understands.
    #[error("snapshot schema version {found} is unsupported (this build expects {expected})")]
    VersionMismatch {
        /// Version recorded in the snapshot.
        found: u32,
        /// Version this build produces/consumes.
        expected: u32,
    },
}

/// A serializable capture of the entire engine state.
///
/// Per the design contract the whole engine is one serde value with a schema
/// `version`; this newtype is that value plus a top-level version tag so an adapter
/// can gate on it. Round-tripping a `Snapshot` through any serde format and calling
/// [`Pack::restore`] reproduces the original trajectory exactly (see the replay
/// test). The inner state is private; construct one via [`Pack::snapshot`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Snapshot {
    /// Schema version of the captured state (mirrors the pack's own `version`).
    pub version: u32,
    /// The full ground-truth pack state.
    pack: Pack,
}

/// A `(series, parallel)` cell index was out of range for the pack's topology.
#[derive(Debug, Error, PartialEq)]
#[error("cell index {s}S{p}P is out of range for a {series}S{parallel}P pack")]
pub struct CellIndexError {
    /// Requested series index.
    pub s: usize,
    /// Requested parallel index.
    pub p: usize,
    /// Pack series count.
    pub series: u16,
    /// Pack parallel count.
    pub parallel: u16,
}

/// One physical cell's ground-truth state plus its static manufacturing factors.
///
/// The dynamic ECM state lives in [`CellModel`]/[`EcmState`]; the two factors are
/// fixed at construction (from [`Scatter`] or an explicit weak-cell override) and
/// scale the cell's effective capacity and resistance. Aging's `soh_*` multipliers
/// are their dynamic siblings and compose on top of them — see [`CellAging`], which
/// lives here rather than in [`EcmState`] precisely so that the [`CellModel`] enum
/// stays swappable for a porous-electrode model later.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Cell {
    /// Dynamic equivalent-circuit state.
    model: CellModel,
    /// Static capacity multiplier: effective capacity = nominal × this. `> 0`.
    capacity_factor: f64,
    /// Static `R0` multiplier: effective `R0` = nominal × this. `> 0`.
    r0_factor: f64,
    /// Health: the two `soh_*` multipliers and the accumulators behind them. Exactly
    /// `1.0`/`1.0` and inert unless the pack has aging configured.
    aging: CellAging,
    /// Internal-short leakage conductance \[S\] across this cell's own terminals;
    /// `0.0` on a healthy cell. Set by [`crate::faults::Fault::SoftInternalShort`].
    ///
    /// Stored as a conductance, not a resistance: it is added to the group's
    /// conductance sum (exactly where the balancing bleed goes, but per cell), so the
    /// solve never divides by it. See [`crate::faults`] for why the shunt is *not*
    /// folded into the cell's Thévenin source.
    #[serde(default)]
    shunt_g: f64,
    /// Exothermic budget left and vent latch. Deliberately its own field rather than
    /// part of `aging`: a pack with `aging: None` never wears out but must still be
    /// able to burn (see [`CellRunaway`]).
    #[serde(default)]
    runaway: CellRunaway,
}

impl Cell {
    /// The resistance multiplier the electrical solve actually uses: static
    /// manufacturing factor × aging's resistance growth.
    ///
    /// Every call to [`cell_source`] goes through this, including the one inside the
    /// [`SourceCache`] staleness assert — the memo's invariant is stated in terms of
    /// *this* product, not of `r0_factor` alone.
    fn eff_r0_factor(&self) -> f64 {
        self.r0_factor * self.aging.resistance_multiplier()
    }

    /// The capacity \[Ah\] the electrical solve actually uses: the chemistry's
    /// nominal × this cell's static manufacturing factor × aging's capacity fade.
    ///
    /// The resistance sibling of [`Self::eff_r0_factor`], and it exists for the same
    /// reason: every call to [`CellModel::source`] goes through it, including the one
    /// inside the [`SourceCache`] staleness assert, so the memo's invariant is
    /// stated in terms of *this* product and there is exactly one expression to get
    /// wrong. The equivalent circuit ignores it; a single-particle cell needs it to
    /// turn a current into a flux.
    ///
    /// Note this is the **product**, unlike the pair [`CellModel::advance`] takes.
    /// That split exists to keep `soc_true` meaning "fraction of the capacity this
    /// cell has today"; a Thévenin source has no SOC scale to preserve, so folding
    /// them is not a shortcut here, it is the whole of what the source needs.
    fn eff_capacity_ah(&self, cap_ah: f64) -> f64 {
        cap_ah * self.capacity_factor * self.aging.capacity_multiplier()
    }

    /// The capacity state of health this cell **reports**, in (0, 1\]: what
    /// [`CellView::soh_capacity`] shows and what [`Telemetry::soh_capacity`] weights.
    ///
    /// Not [`Self::eff_capacity_ah`]'s multiplier, though without a film it is the same
    /// number. That one is what the cell model is *told*; this is what the cell *has*. The
    /// SEI film takes lithium out of the negative electrode, so its loss is inside the model
    /// and only a read of the electrodes can report it: the multiplier times the share of
    /// its fresh window the cell's electrodes still span — see [`CellAging`]. Dead plated
    /// lithium (Phase 12 slice C) is read the same way, through the same door.
    fn soh_capacity_reported(&self, chem: &ChemistryParams) -> f64 {
        match self.model.electrode_capacity_fraction(chem) {
            Some(held) => self.aging.capacity_multiplier() * held,
            None => self.aging.capacity_multiplier(),
        }
    }

    /// The resistance growth factor this cell **reports**, `>= 1`: what
    /// [`CellView::soh_resistance`] shows. The sibling of [`Self::soh_capacity_reported`],
    /// split from [`Self::eff_r0_factor`]'s multiplier for the same reason: a film adds its
    /// resistance in series, not through the multiplier.
    ///
    /// With a film the answer is `multiplier·r/(r − r_film)`, `r` the cell's Thévenin
    /// resistance \[ohms\] from its memoisable source: what the cell presents over what an
    /// unworn one would, the film taken out before the multiplier is divided out. The
    /// per-cell sibling of the ratio [`Telemetry::soh_resistance`] reports, and equal to it
    /// on a single cell. `cap_ah` is the chemistry's nominal capacity \[Ah\], which the
    /// source needs.
    fn soh_resistance_reported(&self, chem: &ChemistryParams, cap_ah: f64) -> f64 {
        match self.model.film_resistance_ohm(chem) {
            Some(r_film) => {
                let (_, r) =
                    self.model
                        .source(chem, self.eff_r0_factor(), self.eff_capacity_ah(cap_ah));
                self.aging.resistance_multiplier() * r / (r - r_film)
            }
            None => self.aging.resistance_multiplier(),
        }
    }
}

/// One cell's SEI film, returned by [`Pack::cell_film`]. Ground truth.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct FilmView {
    /// Film thickness \[m\], the chemistry's `[spm.sei].initial_thickness_m` on a fresh cell.
    /// On a `Dfn` cell, whose film grows node by node, the mean across the negative electrode.
    pub thickness_m: f64,
    /// Lithium \[mol\] the film has taken from the negative electrode since the cell was
    /// built — the initial film's own lithium not counted.
    pub lithium_lost_mol: f64,
    /// Resistance \[ohms\] the film's growth has added; `0.0` on a fresh cell. On a `Dfn`
    /// cell the nodes' films taken in parallel, which is the `Spm`'s series value when the
    /// film is even (see `dfn::film_resistance_ohm`).
    pub resistance_ohm: f64,
    /// Energy \[J\] the lithium the film took on the last time-advancing step carried, at the
    /// graphite's potential against lithium metal; `None` until a step has advanced time
    /// (and after a restore), `0.0` on a step with no aging tick.
    ///
    /// # What it is in the energy ledger
    /// Read the cell's stored energy per electrode, each against lithium metal: lithium in
    /// the negative is worth `−U_n` per coulomb and in the positive `−U_p`, so a discharge
    /// of `dq` changes it by `−(U_p − U_n)·dq` as it must. Withdrawing lithium from the
    /// negative into the film then **raises** that stored energy by `U_n·dq` — the lithium
    /// is booked out of the graphite at its potential, not at the cell's voltage, which
    /// would be 30–40 times larger. So `ΔW = −∫V·I·dt − ∫Q·dt + Σ energy_last_step_j`,
    /// measured to 2.3e-9 over a hot year **at rest** (`sei_film.rs`); under current it holds
    /// to the accuracy of the heat integral, which is not exact. The SEI reaction's own heat (the
    /// lithium and the electrolyte going into the film) is not in the parameter set and is
    /// not modelled.
    pub energy_last_step_j: Option<f64>,
}

/// The lithium plated as metal on one cell's negative electrode, returned by
/// [`Pack::cell_plating`]. Ground truth.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct PlatingView {
    /// Reversible plated lithium \[mol\]: metal that strips back where the graphite's
    /// potential rises above lithium's.
    pub reversible_mol: f64,
    /// Dead plated lithium \[mol\]: the chemistry's `dead_share` of everything that plated,
    /// lost at once and for good.
    pub dead_mol: f64,
    /// [`Self::reversible_mol`] as charge, a fraction of the chemistry's rated
    /// `capacity_ah` \[-\]: what a client prints as a percentage of the cell.
    pub reversible_fraction: f64,
    /// [`Self::dead_mol`] as charge, a fraction of the chemistry's rated `capacity_ah` \[-\].
    /// Not the capacity the cell has lost to it, which is read off the electrodes' window
    /// (`CellView::soh_capacity`) and differs from this by the window's own size.
    pub dead_fraction: f64,
}

/// A parallel group: the cells wired in parallel that share one terminal node.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct ParallelGroup {
    /// The `parallel` cells in this group.
    cells: Vec<Cell>,
}

/// A read-only view of one cell's ground-truth state, returned by [`Pack::cell`].
///
/// This is the engine's *true* per-cell state — distinct from anything the BMS can
/// sense (the BMS sees group-level sensors only, from Phase 2 on).
///
/// Serde for the same reason as [`Telemetry`] — adapters put it on a socket — and
/// with the same consequence: these field names are a wire contract, versioned by
/// the adapter's API version rather than by [`SNAPSHOT_VERSION`]. Note this is a
/// *view*, not stored state: deserializing one produces a detached value, never a
/// handle onto a pack.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct CellView {
    /// Ground-truth state of charge, in \[0, 1\].
    pub soc: f64,
    /// How far past empty this cell has been driven, as a fraction of its capacity;
    /// `0.0` on any cell that is not in voltage reversal.
    ///
    /// **On an equivalent circuit this is the other half of [`Self::soc`], not a second
    /// opinion about it.** The cell's true position is `soc − soc_deficit`; the pair is
    /// split so that `soc` can keep its documented `[0, 1]` range for the tables and
    /// thresholds that index on it. There it is non-zero only while `soc` reads `0.0`, so
    /// the two never carry information at the same time.
    ///
    /// **A single-particle cell breaks that last promise, on purpose.** Its deficit is the
    /// charge a reversal carried because the particle could not give it — either its bulk
    /// was empty, or its *surface* was while the bulk still held some. In the second case
    /// the deficit coexists with a charge state above zero until rest lets the particle pay
    /// it back, which is why the browser page labels this row `over-drained` rather than
    /// `past empty`. See [`crate::SpmState::soc_deficit`] and `docs/plans/porous-reversal.md`.
    ///
    /// Reading it is how a client tells a cell that has *stopped* at empty from one that
    /// is being driven through it — the first is resting, the second has a falling
    /// open-circuit voltage and is absorbing energy from whatever is driving it. See
    /// [`crate::EcmState::soc_deficit`] and `docs/plans/low-clamp-reversal.md`.
    pub soc_deficit: f64,
    /// Cell temperature \[K\].
    pub temp_k: f64,
    /// Total overpotential \[V\] across the cell's internal dynamics,
    /// discharge-positive: everything between `OCV(soc)` and the terminal that is
    /// **not** the instantaneous ohmic drop.
    ///
    /// Filled from [`crate::CellModel::overpotential_v`], and model-neutral in both
    /// name and value — for an equivalent circuit it is `Σ V_rc`, for a
    /// porous-electrode cell it is the sum of the kinetic and concentration
    /// overpotentials. Every cell model has one.
    ///
    /// Was `v_rc_sum` through v9. That name named an ECM internal an SPM cell does
    /// not have, and the only value such a cell could have reported under it is
    /// `0.0` — indistinguishable, to a plotting client, from a real measurement of
    /// an unpolarized cell. The rename waited for this slice because the field is a
    /// **wire contract** (see above) and renaming it is exactly what the adapters'
    /// API versions are bumped for: `sim_server::API_VERSION` and
    /// `sim_wasm::WASM_API_VERSION` both went 1 → 2 with it.
    pub overpotential_v: f64,
    /// Static capacity multiplier applied to this cell.
    pub capacity_factor: f64,
    /// Static `R0` multiplier applied to this cell.
    pub r0_factor: f64,
    /// Capacity state of health in (0, 1\]: effective capacity = nominal ×
    /// [`Self::capacity_factor`] × this. Exactly `1.0` without aging.
    pub soh_capacity: f64,
    /// Resistance growth factor `>= 1`: effective `R0` = nominal ×
    /// [`Self::r0_factor`] × this. Exactly `1.0` without aging.
    ///
    /// **It grows the RC pairs too, and the asymmetry is the surprising part:** an
    /// equivalent circuit's `[[rc]]` resistances are scaled by *this alone*, without
    /// [`Self::r0_factor`]. A weak or badly-scattered cell has a bigger `R0` and nominal
    /// RC pairs; an *aged* cell has both bigger, and its RC time constants lengthen with
    /// them because the capacitances are untouched. See
    /// `docs/plans/rc-resistance-growth.md` for why the static factor was kept out.
    pub soh_resistance: f64,
    /// Internal-short leakage conductance \[S\] across this cell's terminals; `0.0`
    /// on a healthy cell.
    ///
    /// A conductance rather than a resistance because that is what is stored and what
    /// the solve adds (parallel shorts compose by addition); the equivalent
    /// resistance is its reciprocal.
    pub internal_short_conductance_s: f64,
    /// Exothermic energy \[J\] this cell has not released yet.
    ///
    /// Starts at the chemistry's `runaway_energy_j` (`0.0` without a `[safety]`
    /// section), falls only while the cell is above onset, and reaching `0.0` means the
    /// cell has burned out — it can no longer self-heat, whatever its temperature.
    pub runaway_energy_remaining_j: f64,
    /// Whether this cell has ever reached the chemistry's vent temperature.
    ///
    /// Irreversible, and deliberately *only* a report: v1 does not model what venting
    /// does to a cell (mass loss, ejected electrolyte, the end of it being a battery).
    /// See [`crate::runaway`].
    pub vented: bool,
    /// Bulk minus surface stoichiometry on the **negative** electrode,
    /// discharge-positive, on the same scale [`Self::soc`] uses — or `None` on a cell
    /// model that has no surface.
    ///
    /// The gradient an equivalent circuit cannot have. Where [`Self::overpotential_v`]
    /// reports what a concentration gradient *costs in volts*, this reports the gradient,
    /// and a reader can watch it stand up under load and collapse at rest.
    ///
    /// `None` for `Ecm1Rc` and `Ecm2Rc`, and deliberately not `0.0` — see
    /// [`crate::CellModel::surface_gap`], which is also where the units argument lives.
    /// A positive number means the surface is further through the discharge than the bulk
    /// is, which is true of *both* electrodes at once on a discharge even though their
    /// stoichiometries move in opposite directions.
    ///
    /// # Read with [`Self::soc`], not against it
    /// `soc` is clamped to \[0, 1\]; this is a difference of two **unclamped** window
    /// fractions and carries no clamp on either side. Subtracting one from the other is
    /// therefore meaningless — measured, an overcharged pack at rest shows `+0.186667`
    /// of pure clamp that way, with no gradient anywhere in it.
    pub surface_gap_neg: Option<f64>,
    /// The same on the **positive** electrode. See [`Self::surface_gap_neg`].
    ///
    /// Usually the larger of the two by several times — measured at `0.331415` against
    /// the negative's `0.058047` at a 3 C DFN cut-off — because on these chemistries it is
    /// the positive electrode that saturates and ends a hard discharge. `soc` is defined
    /// from the negative, so the electrode the state of charge is named after is *not*
    /// the one carrying the gradient that stops the cell.
    pub surface_gap_pos: Option<f64>,
    /// The current \[A\] this cell carried over the last step that advanced time,
    /// discharge-positive — or `None` if no such step has run.
    ///
    /// **The parallel split, which is where the imbalance physics is.** Inside a group
    /// every cell sees the same node voltage and takes `I_k = (E_k − V)/R_k`, so a
    /// low-resistance or high-SOC cell carries more of the load. That is the one piece of
    /// the solve `CLAUDE.md` singles out with an instruction not to shortcut, and until
    /// this field existed no client could see it happening — only its integral, hours
    /// later, as a spread in state of charge.
    ///
    /// # Three things it is not
    ///
    /// * **Not the terminal current.** This is the cell's *internal branch* current: what
    ///   moves charge through the electrodes, drains SOC, drives the RC pairs and is
    ///   charged for throughput. A cell with an internal short passes a further
    ///   `V_node ·` [`Self::internal_short_conductance_s`] through the shunt, which never
    ///   leaves the cell, so its terminal current is smaller by exactly that.
    /// * **Not a quantity that sums to the pack current, in general.** Over a group these
    ///   sum to [`crate::Telemetry::i_actual`] *plus* every shunt and bleed current in it
    ///   — the cells supply the external load and the leakage both. On a fault-free pack
    ///   with no balancing switch closed the two are the same number, which is the case
    ///   the property test in `sim-core/tests/properties.rs` states.
    /// * **Not `0.0` when unknown.** A resting cell genuinely carries `0.0 A`, so the
    ///   absence has to be a different value — the same argument
    ///   [`Self::surface_gap_neg`] makes. `None` means one thing only: no step at all has
    ///   run since this pack was **built or deserialized**. A zero-length probe step fills
    ///   it like any other, so this is the split the last `step` call solved for.
    ///   (Deliberately unlike `overpotential_v` on a porous cell, which a probe leaves
    ///   alone; the argument is on the `CellCurrents` buffer behind this field.)
    /// * **Not the split at the state you are looking at, after a real step.** A
    ///   time-advancing step solves the split from the state it *starts* from — against
    ///   each cell's end-of-step line, `docs/plans/end-of-step-split.md` — and that is the
    ///   current each cell was advanced with; then it moves the cells. So after a `dt > 0`
    ///   step this reads the split the step advanced with, and a `dt == 0` probe at the
    ///   same demand re-solves at the moved state against the start-of-step line and reads
    ///   a different one. `sim-core/tests/cell_current.rs` pins both.
    ///
    /// # "Restored" is two different things here
    ///
    /// [`Pack::restore`] of a [`Snapshot`] *value* is a clone and touches serde not at
    /// all, so an in-process restore carries this reading across with it. A pack rebuilt
    /// from bytes — the path `sim-wasm` and `sim-server` take, and the only path on which
    /// `#[serde(skip)]` means anything — starts cold and reads `None` for exactly one
    /// step. Neither is wrong: a clone genuinely did take that step. The value is a
    /// report about a step rather than saved state, so the *trajectory* is identical on
    /// both paths; what differs is one frame of one field.
    ///
    /// On a voltage hold cut into pieces (`docs/plans/plating-hold-pieces.md`) it is the **last**
    /// piece's split, not a mean over the step, as every other state in the frame is.
    pub current_a: Option<f64>,
}

/// Per-cell start-of-step Thévenin `(E, R)`, carried across the step boundary.
///
/// A **memo of a pure function of pack state**, not state itself: entry `i` is
/// exactly
/// `cell_i.model.source(chem, cell_i.eff_r0_factor(), cell_i.eff_capacity_ah(cap_ah))`
/// in series-major / parallel-minor order. `step`'s end-of-step reporting pass computes those values
/// for every cell, and the next step's start-of-step aggregation would recompute
/// them from unchanged state — so the reporting pass fills this and the next step
/// reads it, halving the per-cell table lookups (perf item 3 in
/// `docs/plans/pack-step-perf.md`).
///
/// Empty means cold: recompute and refill. That is always *correct*, only slower,
/// which is what makes the invalidation rule safe to get wrong in the conservative
/// direction. Anything that mutates cell state or either effective factor outside
/// `step` must clear it (today: [`Pack::set_cell_factors`]).
///
/// # Purity survived a nonlinear model, and that was not automatic
/// A single-particle cell's source is a **tangent**, and a tangent taken at an
/// arbitrary iterate would not be a function of state at all — it would depend on
/// where the solve happened to be looking, and this memo's whole contract
/// ("bit-for-bit what a recompute would give") would collapse. It holds because the
/// operating point the tangent is taken at, `SpmState::i_last`, is itself *state*:
/// it is written by `advance` and it is in the snapshot.
///
/// **Slice D's answer, since it iterates the solve: the memo stays exactly this — the
/// tangent at `i_last` — and in-flight iterates are never written into it.** Not
/// "ECM-only" and not "keyed by the operating point": there is only ever one operating
/// point worth memoising, because only the first pass of a step reads this and the
/// first pass is by definition the one taken at start-of-step state. Passes two
/// onwards iterate in a scratch buffer `step` owns, allocated only when the pack has a
/// nonlinear cell. That is a *structural* guarantee rather than a sequencing one — it
/// does not depend on the end-of-step reporting pass running to overwrite scribbles,
/// which would have made the invariant conditional on every early-exit path in `step`.
/// The debug assertion below therefore still means what it has always meant.
///
/// Aging mutates **both** `soh_resistance` and `soh_capacity`, one half of each of
/// the two products above — and neither needs invalidation, because the aging update
/// is sequenced *before* the end-of-step reporting pass that fills this. The pass
/// therefore memoises post-aging sources. Aging after the pass would poison the next
/// step silently, and only a debug build would notice. `soh_capacity` joined that
/// argument in Phase 6 slice C2 and inherits it unchanged: it is the same tick, the
/// same ordering, and the equivalent circuit does not even read it.
///
/// An internal short is deliberately **not** part of this — neither an injected one nor
/// the one a plating cell can grow. Both enter the solve as a conductance on the group
/// node rather than as a transform of the cell's source (see [`crate::faults`]), so the
/// invariant above is literally unchanged by them and a short needs no invalidation
/// either. That is what lets the plating roll sit inside the aging tick, which runs
/// after the electrical solve and before the pass that fills this.
///
/// Two deliberate impls:
///
/// * **`PartialEq` is always `true`.** Two packs whose state is equal *are* equal,
///   whether or not one happens to have a warm memo — and a serde round-trip
///   deliberately produces a cold one (see below), so anything else would make
///   `snapshot != roundtrip(snapshot)`. The cost is that
///   `zero_length_step_does_not_mutate_state` can no longer see cache corruption;
///   the `debug_assert` in `step`'s warm path is the compensating guard, and it
///   turns *every* debug-mode test into a staleness check.
/// * **`Debug` prints the length only.** A thousand `(f64, f64)` pairs in every
///   `{:?}` of a pack is noise, and they are recomputable from what is printed
///   alongside.
///
/// The field is `#[serde(skip)]`: no bytes are emitted, so **no `SNAPSHOT_VERSION`
/// bump** — v5 blobs stay exactly as they were — and a restored pack starts cold
/// and recomputes, which reproduces the trajectory bit-for-bit because a cold
/// compute is by definition what the memo holds.
/// `Default` is the one derive that matters: `#[serde(skip)]` uses it to produce the
/// (cold, therefore correct) memo a deserialized pack starts with. The type needs no
/// `Serialize`/`Deserialize` of its own precisely because it is never written out.
#[derive(Clone, Default)]
struct SourceCache(Vec<(f64, f64)>);

impl PartialEq for SourceCache {
    fn eq(&self, _other: &Self) -> bool {
        true
    }
}

impl std::fmt::Debug for SourceCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "SourceCache({} cells)", self.0.len())
    }
}

/// The current \[A\] each cell carried over the last step that advanced time,
/// series-major / parallel-minor. Read out through [`CellView::current_a`].
///
/// # A third kind of buffer, and the reason it needs saying
///
/// This pack owns three `#[serde(skip)]` buffers now, and the rule that separates them is
/// what each is allowed to do across a step boundary:
///
/// * [`StepScratch`] is **written before it is read inside one step**. Its doc says
///   outright that a buffer carrying a value across the boundary "would be state".
/// * [`SourceCache`] **is** carried across, and is correct because a cold recompute
///   reproduces it bit-for-bit. That is what lets a restored pack start empty.
/// * This is carried across and is **not** recomputable: re-deriving the split needs the
///   pack current, and no pack stores one. It is a **report about the step that just
///   happened**, not state and not a memo.
///
/// What keeps that from being a determinism hole is that nothing reads it back into the
/// physics. `Pack::step` writes it and [`Pack::cell`] reads it; no solve, no integrator
/// and no estimator ever sees it. A pack rebuilt from a serialized snapshot therefore
/// takes exactly the trajectory it would have taken, and the only observable difference is
/// that [`CellView::current_a`] is `None` until its next step — which is precisely what
/// `None` is defined to mean.
///
/// Empty means "no step at all has run since this pack was built or deserialized" — note
/// that [`Pack::restore`] of a [`Snapshot`] value is a *clone*, so an in-process restore
/// carries the buffer across and only a rebuild from bytes starts cold.
///
/// # It is deliberately **not** in the `dt > 0` family, and that was a decision
///
/// A zero-length probe fills this like any other step. The obvious-looking alternative was
/// to gate it the way the vent latch, the BMS sensor clock, the aging sub-clock and the
/// fault queue are gated, and it is wrong here for two reasons that are worth writing down
/// because the surface similarity is strong:
///
/// * **That family's premise is "an observation must not mutate state", and this is not
///   state.** Nothing in the physics reads it back. Writing it on a probe changes no
///   trajectory and latches nothing irreversible; it is the same category of act as
///   filling in the [`crate::Telemetry`] the probe returns.
/// * **A probe is exactly when a client most needs it.** The browser page samples a fresh
///   or freshly loaded session with `step(0.0, …)` precisely so the reader sees what the
///   pack *is* rather than a row of dashes. Gated, this would have been the one field that
///   call could not answer — and the page's pack-grid metric for it would have hidden
///   itself on every scenario load.
///
/// So the reading means "the split the last `step` call solved for": on a time-advancing
/// step that is the split the cells were advanced with, and on a probe it is
/// the split at the state the probe found. That differs from
/// [`crate::SpmState::i_last`], which a probe leaves alone — and correctly, because
/// `i_last` genuinely *is* snapshot state.
///
/// The two deliberate impls are [`SourceCache`]'s, for its reasons: `PartialEq` is always
/// `true`, because two packs whose state is equal *are* equal whether or not one has
/// stepped since it was deserialized — anything else would make
/// `snapshot != roundtrip(snapshot)` — and `Debug` prints the length because a thousand
/// currents in every `{:?}` of a pack is noise.
/// Each cell's table segments from its last lookups — the OCV table and both axes of the
/// `R0` grid (`crate::ecm::TableHints`) — series-major / parallel-minor: where the next
/// lookups try first. See `crate::ecm::bracket_hinted`.
///
/// # A fourth kind of buffer
///
/// [`CellCurrents`] lists three `#[serde(skip)]` buffers and what each may do across a
/// step boundary. This one is carried across like [`SourceCache`], and unlike it, it has
/// **no invariant at all**: a lookup checks the hint against the table before using it
/// and searches when the check fails, so a hint that is stale, empty or garbage changes
/// the time a step takes and never a bit it produces. That is why nothing invalidates
/// it — not [`Pack::set_cell_factors`], not a restore — and why it needs no staleness
/// assert of its own: the one inside the lookup compares every hinted answer with the
/// search's in a debug build.
///
/// It exists for speed. The pack reads the OCV table twice per cell per step on an
/// equivalent-circuit pack — once for the end-of-step slope, once for the next step's
/// source — and the `R0` grid once, and a cell almost never leaves its segments in one
/// step. Measured in `docs/plans/ocv-segment-hint.md`.
///
/// The impls are [`SourceCache`]'s, for its reasons: `PartialEq` always `true` (a
/// deserialized pack starts empty, so anything else would make
/// `snapshot != roundtrip(snapshot)`), `Debug` prints the length.
#[derive(Clone, Default)]
struct OcvHints(Vec<crate::ecm::TableHints>);

impl PartialEq for OcvHints {
    fn eq(&self, _other: &Self) -> bool {
        true
    }
}

impl std::fmt::Debug for OcvHints {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "OcvHints({} cells)", self.0.len())
    }
}

#[derive(Clone, Default)]
struct CellCurrents(Vec<f64>);

/// The energy \[J\] each cell's SEI film took on the last time-advancing step,
/// series-major: the lithium it consumed, at the graphite's potential against lithium
/// metal. Empty on a pack that grows no film. A report, like [`CellCurrents`] and on its
/// terms — `#[serde(skip)]`, empty after a restore, and read by no physics. See
/// [`FilmView::energy_last_step_j`].
#[derive(Clone, Default)]
struct FilmEnergy(Vec<f64>);

impl PartialEq for FilmEnergy {
    fn eq(&self, _other: &Self) -> bool {
        true
    }
}

impl std::fmt::Debug for FilmEnergy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "FilmEnergy({} cells)", self.0.len())
    }
}

impl PartialEq for CellCurrents {
    fn eq(&self, _other: &Self) -> bool {
        true
    }
}

impl std::fmt::Debug for CellCurrents {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "CellCurrents({} cells)", self.0.len())
    }
}

/// Every buffer a step needs and no step needs to keep: owned by the pack purely so
/// the allocator is not asked for one on every step.
///
/// This is the "remaining per-step allocations" lever named in
/// `docs/plans/pack-step-perf.md`, taken. A fully-featured step allocated seven times
/// before it existed — three of them ~8 KB at 1000 cells — and allocates nothing now.
///
/// # The rule that makes this scratch and not state
///
/// **Every field here is written before it is read, within a single step.** That is
/// what the name claims and it is not decoration: a buffer that carried a value
/// across the step boundary would be state, it would be missing from the snapshot
/// (this field is `#[serde(skip)]`), and a restored pack would then diverge from a
/// live one on its very next step. That is the same hazard [`SourceCache`] manages,
/// with the opposite resolution — the memo is *deliberately* carried across the
/// boundary and is correct because a cold recompute reproduces it exactly, whereas
/// nothing here may be carried at all.
///
/// So each buffer is cleared at the top of its own use, unconditionally, including on
/// the arms that then leave it empty. Clearing where the old code wrote `Vec::new()`
/// is what keeps a length-carries-meaning field honest: `bleed_g` empty means "no
/// bleed anywhere" and `v_group` empty means "nothing sensed this pack", so a stale
/// buffer surviving into a step whose config no longer fills it would be read as data.
///
/// Two allocations inside a step are deliberately *not* here, and both are on the
/// path where a pack is on fire: the per-cell exothermic state gathered only once a
/// cell reaches onset, and the two reaction buffers in
/// [`crate::thermal::advance_temperatures`]. A pack in thermal runaway has no
/// performance budget, and keeping them out keeps the healthy path's story simple.
///
/// The three deliberate impls are [`SourceCache`]'s, for its reasons: `PartialEq` is
/// always `true` because two packs with equal state are equal whatever their scratch
/// happens to hold, `Debug` prints lengths because the contents are noise, and
/// `Default` is what `#[serde(skip)]` builds on deserialization — empty, which every
/// use site clears anyway.
#[derive(Clone, Default)]
struct StepScratch {
    /// Per-group Thévenin `(E_g, R_g)`, refilled by every pass of the solve.
    group_src: Vec<(f64, f64)>,
    /// Per-group balancing bleed conductance \[S\]; empty when nothing bleeds.
    bleed_g: Vec<f64>,
    /// Per-cell heat generation \[W\], series-major; empty on an isothermal pack.
    heat_w: Vec<f64>,
    /// Per-cell temperature \[K\] handed to the integrator and read back out.
    temps: Vec<f64>,
    /// The integrator's own copy of the temperatures it is differencing.
    thermal_scratch: Vec<f64>,
    /// True group voltages \[V\] on their way into the sensor model.
    v_group: Vec<f64>,
    /// True temperatures \[K\] at the configured probes, likewise.
    temp_probe_k: Vec<f64>,
    /// Per-cell **end-of-step** Thévenin `(E, R)` a linear pack solves against, series-major;
    /// empty on a zero-length step and on a nonlinear pack. See `step_source_shift`.
    step_src: Vec<(f64, f64)>,
    /// The split damping in `Pack::step`'s damping search: every cell's current \[A\],
    /// series-major, at the last accepted pass (`split_acc`) and at this pass's full step
    /// (`split_full`), and each group's node voltage \[V\] at the same two. Filled only on a
    /// nonlinear pack.
    split_acc: Vec<f64>,
    split_full: Vec<f64>,
    node_acc: Vec<f64>,
    node_full: Vec<f64>,
}

impl PartialEq for StepScratch {
    fn eq(&self, _other: &Self) -> bool {
        true
    }
}

impl std::fmt::Debug for StepScratch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "StepScratch({} groups, {} cells)",
            self.group_src.len(),
            self.temps.len()
        )
    }
}

/// A battery pack: the full, ground-truth simulation state.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Pack {
    /// Snapshot schema version.
    version: u32,
    /// Cell chemistry (config; identical for every cell).
    chem: ChemistryParams,
    /// Series element count.
    series: u16,
    /// Parallel cell count per group.
    parallel: u16,
    /// Ground-truth topology: `series` groups, each of `parallel` cells.
    groups: Vec<ParallelGroup>,
    /// Thermal coupling (config; see [`ThermalConfig`]).
    thermal: ThermalConfig,
    /// The battery management system, if this pack has one. Holds the BMS's own
    /// beliefs (SOC estimate, rest timer, last sensor frame) — never ground truth.
    bms: Option<Bms>,
    /// Aging policy plus its sub-clock accumulator, or `None` for a pack that never
    /// wears out. The per-cell health it drives lives on each [`Cell`].
    aging: Option<Aging>,
    /// Injected faults: the queue of what has not fired yet, plus the pack-level
    /// effects of what has. Per-cell effects live on the cells (see
    /// [`crate::faults`]). Empty and free on a healthy pack.
    #[serde(default)]
    faults: FaultState,
    /// The single seeded RNG; its state is part of the snapshot.
    rng: ChaCha8Rng,
    /// Simulation time elapsed \[s\].
    sim_time_s: f64,
    /// Memoised per-cell Thévenin sources; see [`SourceCache`]. Derived, not state.
    #[serde(skip)]
    src_cache: SourceCache,
    /// Reusable per-step buffers; see [`StepScratch`]. Not state — every field is
    /// written before it is read within a step, so an empty one costs a step nothing
    /// but the allocations it was built to avoid.
    #[serde(skip)]
    scratch: StepScratch,
    /// What each cell carried over the last time-advancing step; see [`CellCurrents`].
    /// A report, not state — no physics reads it.
    #[serde(skip)]
    cell_currents: CellCurrents,
    /// What each cell's SEI film took on the last time-advancing step; see [`FilmEnergy`].
    #[serde(skip)]
    film_energy: FilmEnergy,
    /// Each cell's last table segments; see [`OcvHints`]. Speed only — changes no bit.
    #[serde(skip)]
    ocv_hints: OcvHints,
}

impl Pack {
    /// Build a pack from config and a (validated-on-the-way) chemistry.
    ///
    /// # Errors
    /// Returns [`BuildError`] for a zero-sized topology, out-of-range initial
    /// conditions, or an invalid chemistry.
    pub fn new(config: &PackConfig, chem: ChemistryParams) -> Result<Self, BuildError> {
        chem.validate()?;
        if config.series == 0 || config.parallel == 0 {
            return Err(BuildError::ZeroTopology {
                series: config.series,
                parallel: config.parallel,
            });
        }
        if !(0.0..=1.0).contains(&config.initial_soc) {
            return Err(BuildError::BadInitialSoc(config.initial_soc));
        }
        let temp_positive = config.initial_temp_k > 0.0;
        if !temp_positive {
            return Err(BuildError::BadInitialTemp(config.initial_temp_k));
        }
        if let ThermalConfig::Network { k_neighbor_w_per_k } = config.thermal {
            let k_ok = k_neighbor_w_per_k >= 0.0 && k_neighbor_w_per_k.is_finite();
            if !k_ok {
                return Err(BuildError::BadThermalConductance(k_neighbor_w_per_k));
            }
        }
        if let Some(bms) = &config.bms {
            validate_bms(bms, config.series, config.parallel)?;
        }
        if let Some(aging) = &config.aging {
            let period_ok = aging.sub_clock_period_s.is_finite() && aging.sub_clock_period_s >= 0.0;
            if !period_ok {
                return Err(BuildError::BadAgingPeriod(aging.sub_clock_period_s));
            }
            // Refusing here is the whole point of the chemistry's `aging` being an
            // `Option`: a pack asked to age against a parameter set with no
            // coefficients would otherwise run forever at exactly zero fade, which
            // looks identical to a working aging model on a very stable chemistry.
            if chem.aging.is_none() {
                return Err(BuildError::MissingAgingParams {
                    chem_id: chem.meta.id.clone(),
                });
            }
            if aging.calendar == CalendarModel::Film {
                let model = match config.cell_model {
                    CellModelConfig::Spm { .. } | CellModelConfig::Dfn { .. } => None,
                    CellModelConfig::Ecm => Some("Ecm"),
                    CellModelConfig::SpmEnsemble { .. } => Some("SpmEnsemble"),
                };
                if let Some(model) = model {
                    return Err(BuildError::FilmUnsupportedModel { model });
                }
                // A missing `[spm]` is refused below, by the model's own check.
                if chem.spm.as_ref().is_some_and(|spm| spm.sei.is_none()) {
                    return Err(BuildError::MissingSeiParams {
                        chem_id: chem.meta.id.clone(),
                    });
                }
            }
            if aging.plating == PlatingModel::Reaction {
                let model = match config.cell_model {
                    CellModelConfig::Dfn { .. } => None,
                    CellModelConfig::Ecm => Some("Ecm"),
                    CellModelConfig::Spm { .. } => Some("Spm"),
                    CellModelConfig::SpmEnsemble { .. } => Some("SpmEnsemble"),
                };
                if let Some(model) = model {
                    return Err(BuildError::PlatingReactionUnsupportedModel { model });
                }
                // A missing `[dfn]` is refused below, by the model's own check.
                if chem.dfn.as_ref().is_some_and(|dfn| dfn.plating.is_none()) {
                    return Err(BuildError::MissingPlatingParams {
                        chem_id: chem.meta.id.clone(),
                    });
                }
            }
        }
        // Same refusal as aging's, for the same reason: a pack configured for
        // porous-electrode physics against a chemistry that cannot describe an
        // electrode has no defensible fallback. Falling back to the equivalent
        // circuit would be worse than failing — the run would look like it
        // worked.
        if let CellModelConfig::Spm { shells }
        | CellModelConfig::Dfn { shells, .. }
        | CellModelConfig::SpmEnsemble { shells, .. } = config.cell_model
        {
            if chem.spm.is_none() {
                return Err(BuildError::MissingSpmParams {
                    chem_id: chem.meta.id.clone(),
                });
            }
            if !(spm::MIN_SHELLS..=spm::MAX_SHELLS).contains(&shells) {
                return Err(BuildError::BadShellCount {
                    shells,
                    min: spm::MIN_SHELLS,
                    max: spm::MAX_SHELLS,
                });
            }
        }
        if let CellModelConfig::Dfn {
            nodes_negative,
            nodes_separator,
            nodes_positive,
            ..
        } = config.cell_model
        {
            if chem.dfn.is_none() {
                return Err(BuildError::MissingDfnParams {
                    chem_id: chem.meta.id.clone(),
                });
            }
            for (region, nodes) in [
                ("negative", nodes_negative),
                ("separator", nodes_separator),
                ("positive", nodes_positive),
            ] {
                if !(dfn::MIN_NODES..=dfn::MAX_NODES).contains(&nodes) {
                    return Err(BuildError::BadNodeCount {
                        region,
                        nodes,
                        min: dfn::MIN_NODES,
                        max: dfn::MAX_NODES,
                    });
                }
            }
        }

        if let CellModelConfig::SpmEnsemble {
            particles,
            radius_sigma,
            ..
        } = config.cell_model
        {
            if !(ensemble::MIN_PARTICLES..=ensemble::MAX_PARTICLES).contains(&particles) {
                return Err(BuildError::BadParticleCount {
                    particles,
                    min: ensemble::MIN_PARTICLES,
                    max: ensemble::MAX_PARTICLES,
                });
            }
            if !(radius_sigma.is_finite() && radius_sigma >= 0.0) {
                return Err(BuildError::BadRadiusSigma(radius_sigma));
            }
        }
        let regular_solution = chem
            .spm
            .as_ref()
            .is_some_and(|spm| spm.positive.regular_solution.is_some());
        if regular_solution {
            let model = match config.cell_model {
                CellModelConfig::Spm { .. } => Some("Spm"),
                CellModelConfig::Dfn { .. } => Some("Dfn"),
                CellModelConfig::Ecm | CellModelConfig::SpmEnsemble { .. } => None,
            };
            if let Some(model) = model {
                return Err(BuildError::RegularSolutionNeedsEnsemble {
                    chem_id: chem.meta.id.clone(),
                    model,
                });
            }
        }

        let mut rng = ChaCha8Rng::seed_from_u64(config.seed);
        let n_rc = chem.n_rc();
        let mut groups = Vec::with_capacity(config.series as usize);
        // Series-major, parallel-minor construction so the scatter draw order (and
        // thus the whole trajectory) is a fixed function of the seed and topology.
        for _ in 0..config.series {
            let mut cells = Vec::with_capacity(config.parallel as usize);
            for _ in 0..config.parallel {
                let (capacity_factor, r0_factor) = draw_factors(&mut rng, &config.scatter);
                cells.push(Cell {
                    model: match config.cell_model {
                        CellModelConfig::Ecm => {
                            CellModel::new_ecm(n_rc, config.initial_soc, config.initial_temp_k)
                        }
                        // Validated just above, so the `else` arm is unreachable on a
                        // pack that builds; it exists because `new` must not panic.
                        CellModelConfig::Spm { shells } => match &chem.spm {
                            Some(spm) => CellModel::new_spm(
                                spm,
                                shells,
                                config.initial_soc,
                                config.initial_temp_k,
                            ),
                            None => {
                                CellModel::new_ecm(n_rc, config.initial_soc, config.initial_temp_k)
                            }
                        },
                        CellModelConfig::Dfn {
                            shells,
                            nodes_negative,
                            nodes_separator,
                            nodes_positive,
                        } => match &chem.spm {
                            Some(spm) => CellModel::new_dfn(
                                spm,
                                (nodes_negative, nodes_separator, nodes_positive),
                                shells,
                                config.initial_soc,
                                config.initial_temp_k,
                            ),
                            None => {
                                CellModel::new_ecm(n_rc, config.initial_soc, config.initial_temp_k)
                            }
                        },
                        CellModelConfig::SpmEnsemble {
                            shells, particles, ..
                        } => match &chem.spm {
                            Some(spm) => CellModel::new_ensemble(
                                spm,
                                shells,
                                particles,
                                config.initial_soc,
                                config.initial_temp_k,
                            ),
                            None => {
                                CellModel::new_ecm(n_rc, config.initial_soc, config.initial_temp_k)
                            }
                        },
                    },
                    capacity_factor,
                    r0_factor,
                    aging: CellAging::new(config.initial_soc),
                    shunt_g: 0.0,
                    runaway: CellRunaway::new(chem.safety.as_ref()),
                });
            }
            groups.push(ParallelGroup { cells });
        }

        // The particle radii, drawn after every scatter factor so that choosing this model
        // moves no draw another model makes, and not at all for one particle or no spread
        // (see `ensemble::draw_radii`). Same series-major, parallel-minor order.
        if let (CellModelConfig::SpmEnsemble { radius_sigma, .. }, Some(spm)) =
            (config.cell_model, chem.spm.as_ref())
        {
            for group in &mut groups {
                for cell in &mut group.cells {
                    if let Some(radii) = cell.model.radii_mut() {
                        ensemble::draw_radii(
                            &mut rng,
                            spm.positive.particle_radius_m,
                            radius_sigma,
                            radii,
                        );
                    }
                }
            }
        }

        // Every cell starts with the chemistry's own film when the pack grows one. Validated
        // above: the model is an `Spm` or a `Dfn` and the chemistry has `[spm.sei]`. Draws
        // nothing.
        let film_l0 = config
            .aging
            .filter(|a| a.calendar == CalendarModel::Film)
            .and_then(|_| chem.spm.as_ref()?.sei.as_ref())
            .map(|sei| sei.initial_thickness_m);
        if let Some(l0) = film_l0 {
            for group in &mut groups {
                for cell in &mut group.cells {
                    cell.model.start_film(l0);
                }
            }
        }
        // And with an empty plated-lithium store when it runs plating as a reaction. Validated
        // above: the model is a `Dfn` and the chemistry has `[dfn.plating]`. Draws nothing.
        if config
            .aging
            .is_some_and(|a| a.plating == PlatingModel::Reaction)
        {
            for group in &mut groups {
                for cell in &mut group.cells {
                    cell.model.start_plating();
                }
            }
        }

        // Built after the scatter draws so that adding a BMS cannot shift the
        // per-cell factors a seed produces; `Bms::new` itself draws nothing.
        let bms = config.bms.clone().map(|bms_config| {
            Bms::new(
                bms_config,
                &chem,
                config.series,
                config.initial_soc,
                config.initial_temp_k,
            )
        });

        Ok(Self {
            version: SNAPSHOT_VERSION,
            chem,
            series: config.series,
            parallel: config.parallel,
            groups,
            thermal: config.thermal,
            bms,
            aging: config.aging.map(Aging::new),
            faults: FaultState::default(),
            rng,
            sim_time_s: 0.0,
            // Cold: the first step computes every cell's Thévenin source and fills it.
            src_cache: SourceCache::default(),
            ocv_hints: OcvHints::default(),
            // Empty: the first step allocates each buffer once and every step after
            // it reuses them.
            scratch: StepScratch::default(),
            // Empty: no step has run, so there is no current to report. See
            // [`CellCurrents`] — this is why `CellView::current_a` is an `Option`.
            cell_currents: CellCurrents::default(),
            film_energy: FilmEnergy::default(),
        })
    }

    /// Simulation time elapsed so far \[s\].
    #[must_use]
    pub fn sim_time_s(&self) -> f64 {
        self.sim_time_s
    }

    /// Number of series elements (groups).
    ///
    /// Together with [`Self::parallel`] this is the topology a caller needs in order
    /// to iterate [`Self::cell`] — an adapter serving a per-cell view has to know how
    /// far to count, and reading it back off the [`PackConfig`] it was built from
    /// stops being correct the moment a [`Snapshot`] from elsewhere is restored into
    /// the same slot. Read-only and derived from state that already exists, so no
    /// layout changed and no [`SNAPSHOT_VERSION`] bump is owed.
    ///
    /// Both numbers were already public, incidentally: [`CellIndexError`] reports
    /// them. They were merely unreachable without provoking an error first.
    #[must_use]
    pub fn series(&self) -> u16 {
        self.series
    }

    /// Number of parallel cells per group. See [`Self::series`].
    #[must_use]
    pub fn parallel(&self) -> u16 {
        self.parallel
    }

    /// Capture the entire engine state as a versioned, serializable [`Snapshot`].
    #[must_use]
    pub fn snapshot(&self) -> Snapshot {
        Snapshot {
            version: self.version,
            pack: self.clone(),
        }
    }

    /// Rebuild a pack from a [`Snapshot`]. Continuing from the result reproduces the
    /// original trajectory exactly.
    ///
    /// # Errors
    /// Returns [`RestoreError::VersionMismatch`] if the snapshot's schema version is
    /// not the one this build understands.
    pub fn restore(snapshot: &Snapshot) -> Result<Self, RestoreError> {
        if snapshot.version != SNAPSHOT_VERSION {
            return Err(RestoreError::VersionMismatch {
                found: snapshot.version,
                expected: SNAPSHOT_VERSION,
            });
        }
        Ok(snapshot.pack.clone())
    }

    /// Ground-truth view of the cell at series position `s`, parallel position `p`
    /// (both zero-based). Returns `None` if either index is out of range.
    #[must_use]
    pub fn cell(&self, s: usize, p: usize) -> Option<CellView> {
        let cell = self.groups.get(s)?.cells.get(p)?;
        let gap = cell
            .model
            .surface_gap(&self.chem, cell.eff_capacity_ah(self.chem.cell.capacity_ah));
        Some(CellView {
            soc: cell.model.soc(&self.chem),
            soc_deficit: cell.model.soc_deficit(),
            temp_k: cell.model.temp_k(),
            overpotential_v: cell.model.overpotential_v(
                &self.chem,
                cell.eff_r0_factor(),
                cell.eff_capacity_ah(self.chem.cell.capacity_ah),
            ),
            capacity_factor: cell.capacity_factor,
            r0_factor: cell.r0_factor,
            soh_capacity: cell.soh_capacity_reported(&self.chem),
            soh_resistance: cell.soh_resistance_reported(&self.chem, self.chem.cell.capacity_ah),
            internal_short_conductance_s: cell.shunt_g,
            runaway_energy_remaining_j: cell.runaway.energy_remaining_j,
            vented: cell.runaway.vented,
            surface_gap_neg: gap.map(|(n, _)| n),
            surface_gap_pos: gap.map(|(_, p)| p),
            // Series-major / parallel-minor, like every other per-cell buffer. Empty
            // until a step has advanced time, and `get` is what turns that into the
            // `None` the field documents — not a length check, so the two cannot drift.
            current_a: self
                .cell_currents
                .0
                .get(s * self.parallel as usize + p)
                .copied(),
        })
    }

    /// Ground truth for the SEI film of the cell at series position `s`, parallel position
    /// `p`, or `None` if either index is out of range or the cell grows no film (see
    /// [`crate::CalendarModel::Film`]).
    ///
    /// Not a [`CellView`] field, so no client's wire format changed for it. A pure
    /// function of stored state except [`FilmView::energy_last_step_j`], which is a report
    /// of the last step on [`CellView::current_a`]'s terms.
    #[must_use]
    pub fn cell_film(&self, s: usize, p: usize) -> Option<FilmView> {
        let cell = self.groups.get(s)?.cells.get(p)?;
        Some(FilmView {
            thickness_m: cell.model.film_thickness_m()?,
            lithium_lost_mol: cell.model.film_lithium_mol(&self.chem)?,
            resistance_ohm: cell.model.film_resistance_ohm(&self.chem)?,
            energy_last_step_j: self
                .film_energy
                .0
                .get(s * self.parallel as usize + p)
                .copied(),
        })
    }

    /// Ground truth for the lithium plated on the cell at series position `s`, parallel
    /// position `p`, or `None` if either index is out of range or the cell runs no plating
    /// reaction ([`crate::PlatingModel::Reaction`] is not selected). A pure function of stored
    /// state. See `docs/plans/phase-12-plating.md`.
    #[must_use]
    pub fn cell_plating(&self, s: usize, p: usize) -> Option<PlatingView> {
        let cell = self.groups.get(s)?.cells.get(p)?;
        let (reversible_mol, dead_mol) = cell.model.plated_lithium_mol(&self.chem)?;
        let per_mol = spm::FARADAY_C_PER_MOL / 3600.0 / self.chem.cell.capacity_ah;
        Some(PlatingView {
            reversible_mol,
            dead_mol,
            reversible_fraction: reversible_mol * per_mol,
            dead_fraction: dead_mol * per_mol,
        })
    }

    /// Ground truth for the positive particles of the cell at series position `s`, parallel
    /// position `p`: each one's mean stoichiometry, `0` empty of lithium and `1` full — or
    /// `None` if either index is out of range or the cell model has a single positive
    /// particle (see [`crate::CellModel::positive_particles`]).
    ///
    /// Not a [`CellView`] field, because that view is `Copy` and a fixed array would put
    /// [`crate::ensemble::MAX_PARTICLES`] numbers on the wire for every cell of every pack.
    /// A pure function of stored state, so no snapshot changed shape.
    #[must_use]
    pub fn positive_particles(&self, s: usize, p: usize) -> Option<Vec<f64>> {
        let cell = self.groups.get(s)?.cells.get(p)?;
        cell.model.positive_particles(&self.chem)
    }

    /// The pack's aging clock, or `None` if this pack does not age.
    ///
    /// Exposes the sub-clock's pending interval, which is what makes a mid-period
    /// snapshot legible: aging state is not only the per-cell health in
    /// [`CellView`], it is also how far along the pack is towards its next update.
    #[must_use]
    pub fn aging(&self) -> Option<&Aging> {
        self.aging.as_ref()
    }

    /// The pack's injected-fault state: what is queued, and what is in effect.
    ///
    /// Per-cell effects are not here — a soft internal short shows up as
    /// [`CellView::internal_short_conductance_s`], and a weak cell as that cell's
    /// static factors.
    #[must_use]
    pub fn faults(&self) -> &FaultState {
        &self.faults
    }

    /// Queue a [`Fault`] to fire at simulation time `at_s`.
    ///
    /// It fires on the first step whose interval `[t, t + dt)` contains `at_s`, at the
    /// **start** of that step, before the electrical solve — so the firing step is
    /// also the first step to feel it. A timestamp already in the past fires on the
    /// next stepping step rather than being dropped, and no fault fires on a
    /// zero-length probe step. See [`crate::faults`] for the reasoning behind all
    /// three rules.
    ///
    /// Faults are applied in timestamp order, ties in scheduling order, so a
    /// trajectory is a function of the scheduling sequence alone.
    ///
    /// # Errors
    /// Returns [`FaultError`] for a non-finite parameter, a non-positive short
    /// resistance, a cell position outside the topology, or a sensor this pack does
    /// not have (including any sensor at all, on a pack with no BMS).
    pub fn schedule_fault(&mut self, at_s: f64, fault: Fault) -> Result<(), FaultError> {
        if !at_s.is_finite() {
            return Err(FaultError::NotFinite {
                field: "at_s",
                value: at_s,
            });
        }
        self.validate_fault(&fault)?;
        self.faults.schedule(at_s, fault);
        Ok(())
    }

    /// Repair the pack: drop every queued fault and every pack-level effect. Returns
    /// how many went away.
    ///
    /// This clears the queue, the external short, the sensor corruptions, and every
    /// cell's internal-short conductance — the mirror of [`Pack::clear_bms_fault`] for
    /// injected faults rather than latched protection.
    ///
    /// **A fired [`Fault::WeakCell`] is not undone by this.** It does not persist as a
    /// fault: it is folded into that cell's static manufacturing factors the moment it
    /// fires, and becomes indistinguishable from an unlucky scatter draw. Restoring
    /// such a cell means calling [`Pack::set_cell_factors`] with the values you want.
    pub fn clear_faults(&mut self) -> usize {
        let mut n = self.faults.clear();
        for group in &mut self.groups {
            for cell in &mut group.cells {
                if cell.shunt_g != 0.0 {
                    cell.shunt_g = 0.0;
                    n += 1;
                }
            }
        }
        // The shunt is not an input to the memoised Thévenin source (see
        // [`crate::faults`]), so unlike `set_cell_factors` this needs no invalidation.
        n
    }

    /// Check a fault's parameters against this pack before it joins the queue.
    fn validate_fault(&self, fault: &Fault) -> Result<(), FaultError> {
        let finite = |field, value: f64| {
            if value.is_finite() {
                Ok(())
            } else {
                Err(FaultError::NotFinite { field, value })
            }
        };
        let cell_in_range = |s: u16, p: u16| {
            if s < self.series && p < self.parallel {
                Ok(())
            } else {
                Err(FaultError::BadCellIndex {
                    s,
                    p,
                    series: self.series,
                    parallel: self.parallel,
                })
            }
        };
        let resistance = |ohms: f64| {
            if ohms.is_finite() && ohms > 0.0 {
                Ok(())
            } else {
                Err(FaultError::BadResistance(ohms))
            }
        };
        // A sensor fault names a sensor that has to exist: group voltages are indexed
        // by series position, probes by their index in the BMS's probe list, and a
        // pack with no BMS has no sensors at all to corrupt.
        let sensor_exists = |sensor: SensorId| {
            let ok = match sensor {
                SensorId::GroupVoltage(g) => self.bms.is_some() && g < self.series,
                SensorId::TempProbe(i) => self
                    .bms
                    .as_ref()
                    .is_some_and(|b| (i as usize) < b.config().temp_probes.len()),
                SensorId::PackCurrent => self.bms.is_some(),
            };
            if ok {
                Ok(())
            } else {
                Err(FaultError::NoSuchSensor { sensor })
            }
        };

        match *fault {
            Fault::WeakCell {
                s,
                p,
                capacity_factor,
                r0_factor,
            } => {
                cell_in_range(s, p)?;
                finite("capacity_factor", capacity_factor)?;
                finite("r0_factor", r0_factor)
            }
            Fault::SoftInternalShort { s, p, ohms } => {
                cell_in_range(s, p)?;
                resistance(ohms)
            }
            Fault::ExternalShort { ohms } => resistance(ohms),
            Fault::SensorStuck { sensor, value } => {
                sensor_exists(sensor)?;
                finite("value", value)
            }
            Fault::SensorOffset { sensor, offset } => {
                sensor_exists(sensor)?;
                finite("offset", offset)
            }
        }
    }

    /// Fire every queued fault due within this step, at start of step.
    ///
    /// Called only when `dt > 0` (see [`crate::faults`]). Ordering matters and is
    /// fixed: the queue is sorted by timestamp with ties in scheduling order, and
    /// each fault is applied in full before the next is read.
    fn fire_due_faults(&mut self, dt: f64) {
        let due = self.faults.take_due(self.sim_time_s + dt);
        for scheduled in due {
            match scheduled.fault {
                Fault::WeakCell {
                    s,
                    p,
                    capacity_factor,
                    r0_factor,
                } => {
                    // Validated in range when scheduled, and topology cannot change.
                    // `set_cell_factors` clears the Thévenin memo, which is exactly
                    // why a `WeakCell` has to land here at start of step: applying it
                    // after the reporting pass would throw away the memo that pass had
                    // just filled, costing a cold step every time.
                    let _ =
                        self.set_cell_factors(s as usize, p as usize, capacity_factor, r0_factor);
                }
                Fault::SoftInternalShort { s, p, ohms } => {
                    if let Some(cell) = self
                        .groups
                        .get_mut(s as usize)
                        .and_then(|g| g.cells.get_mut(p as usize))
                    {
                        // Conductances add: a second short on the same cell is a
                        // second leakage path in parallel with the first.
                        cell.shunt_g += 1.0 / ohms;
                    }
                }
                Fault::ExternalShort { ohms } => self.faults.add_external_short(ohms),
                Fault::SensorStuck { sensor, value } => self
                    .faults
                    .add_sensor_fault(sensor, SensorFaultKind::Stuck(value)),
                Fault::SensorOffset { sensor, offset } => self
                    .faults
                    .add_sensor_fault(sensor, SensorFaultKind::Offset(offset)),
            }
        }
    }

    /// Override one cell's static manufacturing factors (capacity and `R0`
    /// multipliers).
    ///
    /// This is the deterministic "weak cell" / scatter-outlier seam, and it is the
    /// application point [`Fault::WeakCell`] uses when it fires. Factors are clamped
    /// to a positive floor to preserve the group solve's invariants. `s`/`p` are
    /// zero-based series/parallel indices.
    ///
    /// # Errors
    /// Returns [`CellIndexError`] if `(s, p)` is out of range for the topology.
    pub fn set_cell_factors(
        &mut self,
        s: usize,
        p: usize,
        capacity_factor: f64,
        r0_factor: f64,
    ) -> Result<(), CellIndexError> {
        let (series, parallel) = (self.series, self.parallel);
        let cell = self
            .groups
            .get_mut(s)
            .and_then(|g| g.cells.get_mut(p))
            .ok_or(CellIndexError {
                s,
                p,
                series,
                parallel,
            })?;
        cell.capacity_factor = capacity_factor.max(MIN_FACTOR);
        cell.r0_factor = r0_factor.max(MIN_FACTOR);
        // `r0_factor` is an input to the memoised Thévenin source, so the whole memo
        // is now suspect. Dropping it costs one cold step; keeping a stale entry
        // would be a silent physics error. This is *the* invalidation point outside
        // `step` — anything a later phase adds that mutates a cell from outside must
        // do the same (see [`SourceCache`]).
        self.src_cache.0.clear();
        Ok(())
    }

    /// Advance the simulation by `dt` seconds under `demand`. Never panics.
    ///
    /// Ordering within a step: any injected fault due this step fires first (see
    /// [`crate::faults`]), the electrical solve then runs off **start-of-step**
    /// state — solved against each cell's *end-of-step* line, see the module docs — each
    /// cell's internal state is advanced with the current it was
    /// assigned, temperatures are integrated against the heat that current
    /// generated (see [`crate::thermal`]), aging's sub-clock is advanced, and all
    /// telemetry is reported from **end-of-step** state. `env` supplies the thermal
    /// sink — coolant if present, otherwise ambient — and is unused when the pack is
    /// [`ThermalConfig::Isothermal`].
    ///
    /// The aging update's position is load-bearing twice over: it must come after the
    /// temperatures and SOCs it reads have settled, and before the reporting pass that
    /// memoises each cell's Thévenin source. It is also the only place in a step that
    /// can consume randomness besides the sensor sample — a cell that has been plating
    /// rolls there for a soft internal short (see [`crate::plating`]).
    ///
    /// # `dt` with a live thermal network
    /// Temperatures are integrated with automatic sub-stepping, and **there is no
    /// upper limit on `dt`**. Ordinary steps use explicit Euler, whose sub-step is
    /// bounded by a stability ceiling; above roughly **1.7 hours** of `dt` for the
    /// shipped chemistries the sub-step that ceiling asks for would exceed the work
    /// budget, and the step switches to backward Euler, which is unconditionally
    /// stable at any sub-step length. So a months-long aging fast-forward integrates
    /// temperature as soundly as a millisecond GUI step, as the RC update already did by
    /// being exact at any `dt`. The electrical solve joined them last: until
    /// `docs/plans/end-of-step-split.md` it read each cell's start-of-step line and held the
    /// answer across the step, which diverged on parallel groups and voltage holds past a
    /// few hundred seconds.
    ///
    /// Heat generation is still solved once per step, but what the network integrates is
    /// the exact step **mean** of it rather than its first instant: the RC overpotentials
    /// the solve froze are the one part of the heat that moves within the step, and they
    /// have a closed-form mean. Held at the first instant, as it was before
    /// `docs/plans/step-mean-heat.md`, a day-long step burned the day at two thirds of the
    /// right power and landed 6.6 K low on a 20 K rise; it now agrees with a fine `dt` to
    /// 1.5 mK. **[`Telemetry::q_gen_w`] reports an instant, not that mean**: the step's
    /// *last* one, the partner of the end-of-step terminal voltage in the pack energy
    /// ledger. At a coarse `dt` the pack therefore absorbs a little less than that number
    /// times `dt` while an overpotential is still climbing — see the field.
    ///
    /// A cell that crosses the runaway onset *during* a step ignites within it above the
    /// same `dt` where the integrator changes, so live `[safety]` and a fast-forward `dt`
    /// **do** belong in the same run. Below that gate ignition still waits for the start of
    /// the next step (see [`crate::runaway`]); that is bought deliberately, and it is
    /// bounded by the gate — at most 6080 s for the shipped chemistries.
    ///
    /// # A voltage hold on a plating pack is cut into pieces
    /// At a long step a voltage hold is one pack current, chosen so the step ends at the target,
    /// where a real hold starts high and tapers — and plating is where the current is high, so a
    /// cold hold under-booked it by 29 % at 15 min (`docs/plans/phase-12-slice-b-reaction.md`).
    /// On a pack holding a cell that runs the plating reaction, a `Demand::Voltage` step is
    /// therefore run as [`crate::dfn::plating_substeps`] whole steps of equal length (at most
    /// [`crate::dfn::PLATING_SUBSTEP_S`] each), a count fixed by `dt` alone: the electrical
    /// solve, protection, the thermal network, the BMS, aging and faults all run per piece. The
    /// one frame it returns reports every **state** from the last piece and every **rate** —
    /// [`Telemetry::i_actual`], the heats and the leakage currents — as the mean over the pieces,
    /// so `v_terminal · i_actual · dt` and `i_actual · dt` stay the step's energy and charge; its
    /// flags are the union. Every other step is one piece. See
    /// `docs/plans/plating-hold-pieces.md`.
    pub fn step(&mut self, dt: f64, demand: Demand, env: &Env) -> Telemetry {
        let pieces = self.hold_pieces(dt, demand);
        if pieces <= 1 {
            return self.step_once(dt, demand, env);
        }
        #[allow(clippy::cast_precision_loss)]
        let (h, n) = (dt / pieces as f64, pieces as f64);
        let mut flags = EventFlags::empty();
        let mut rates = [0.0_f64; 8];
        let mut film: Vec<f64> = Vec::new();
        let mut last = None;
        for _ in 0..pieces {
            let t = self.step_once(h, demand, env);
            flags |= t.flags;
            for (sum, x) in rates.iter_mut().zip([
                t.i_actual,
                t.q_gen_w,
                t.q_runaway_w,
                t.q_balancing_w,
                t.i_balancing_a,
                t.i_internal_short_a,
                t.i_external_short_a,
                t.i_rejected_a,
            ]) {
                *sum += x;
            }
            if film.is_empty() {
                film.clone_from(&self.film_energy.0);
            } else {
                for (a, b) in film.iter_mut().zip(&self.film_energy.0) {
                    *a += b;
                }
            }
            last = Some(t);
        }
        self.film_energy.0 = film;
        let mut t = last.expect("at least two pieces");
        let [i_actual, q_gen_w, q_runaway_w, q_balancing_w, i_balancing_a, i_internal_short_a, i_external_short_a, i_rejected_a] =
            rates.map(|x| x / n);
        t.flags = flags;
        t.i_actual = i_actual;
        t.q_gen_w = q_gen_w;
        t.q_runaway_w = q_runaway_w;
        t.q_balancing_w = q_balancing_w;
        t.i_balancing_a = i_balancing_a;
        t.i_internal_short_a = i_internal_short_a;
        t.i_external_short_a = i_external_short_a;
        t.i_rejected_a = i_rejected_a;
        t
    }

    /// How many pieces [`Self::step`] cuts a step into: more than one only for a voltage hold
    /// on a pack with a cell running the plating reaction, longer than one cell sub-step.
    fn hold_pieces(&self, dt: f64, demand: Demand) -> usize {
        let plating = self
            .groups
            .iter()
            .any(|g| g.cells.iter().any(|c| c.model.runs_plating()));
        if matches!(demand, Demand::Voltage(_)) && plating {
            dfn::plating_substeps(dt)
        } else {
            1
        }
    }

    /// One step of the pack, whole: [`Self::step`] is this, once or in pieces.
    fn step_once(&mut self, dt: f64, demand: Demand, env: &Env) -> Telemetry {
        let cap_ah = self.chem.cell.capacity_ah;
        let (series, parallel) = (self.series as usize, self.parallel as usize);

        // --- a voltage target outside the pack's declared window is answered at the
        // window, not chased.
        //
        // `V(i)` has no asymptote in either direction, so *every* voltage is reachable
        // and "unreachable" is not a claim this engine can make. What it costs to get
        // there is the point. Measured on a 1S1P LG M50 at 50 % SOC: an `Spm`'s terminal
        // voltage buys a fixed **71.23 mV per doubling of current** — logarithmic, from
        // the Butler–Volmer `asinh`, and it holds unchanged out past 1e11 A. So a 7 V
        // target on a 4.2 V cell is met, exactly, at 108 megaamps; a 10 V one needs 1e30.
        // An `Ecm` and a `Dfn` are asymptotically linear instead and merely need a
        // proportional current, which is how a 1e30 V target reached 5e31 A.
        //
        // Those are not solver failures — the solve converges and the arithmetic is
        // right. They are the honest answer to a question worth refusing, so it is
        // refused here, at the demand, rather than papered over in the solve.
        //
        // # Why this window
        // `v_min`/`v_max` are the chemistry's own declared operating limits, required in
        // every `[cell]` block and carrying provenance (for the shipped LG M50 they are
        // Chen2020's own cut-offs). Nothing is invented: no constant is added, and a
        // target already inside the window is passed through untouched — `clamp` on an
        // in-window value returns it bit-for-bit, so a CC-CV client holding exactly
        // `v_max` is unaffected to the last ULP. Scaling by `series` is what makes it a
        // *pack* terminal window, which is what [`Demand::Voltage`] means.
        //
        // # What this deliberately gives up
        // A `Demand::Voltage` can no longer drive a pack outside its declared window —
        // so it can no longer express "hold this cell above `v_max` until it vents".
        // That capability is not lost, only moved: [`Demand::Current`] is unrefusable by
        // any cell model and reaches every one of those states. The trade is deliberate,
        // because a voltage *hold* outside the window is the one demand whose answer is
        // dominated by the arithmetic of the overpotential rather than by any physics a
        // reader could learn from.
        //
        // # Why no flag
        // [`EventFlags::SOLVE_UNCONVERGED`] already carries two meanings and a third
        // would overload it, and a clamp needs no flag to be visible: the step reports
        // the voltage it actually held and the current it actually drew, which is
        // exactly the difference. Hoisted out of the solve loop below so that the
        // iteration's arithmetic is untouched on every in-window target.
        let demand = match demand {
            Demand::Voltage(v) => Demand::Voltage(v.clamp(
                f64::from(self.series) * self.chem.cell.v_min,
                f64::from(self.series) * self.chem.cell.v_max,
            )),
            other => other,
        };

        // A zero-length step is an observation, not a tick: it must leave the engine
        // exactly as it found it (pinned by `snapshot.rs`, and relied on by the
        // energy-balance property test to read the start-of-step terminal voltage).
        // Every physics update scales by `dt` and so is self-guarding, but the BMS is
        // not — consuming a frame resets its rest timer and can fire an OCV
        // correction, and sampling a new one advances the RNG. So the sensor clock
        // only ticks when time actually passes.
        let sensor_tick = dt > 0.0;

        // --- injected faults fire first, before anything reads pack state, so the
        // step that fires one is also the first step to feel it. Same `dt > 0` gate
        // and the same reason as the sensor clock above: firing a fault is a reaction
        // to information, not to elapsed time, so it must not happen on a probe step.
        if sensor_tick {
            self.fire_due_faults(dt);
        }

        // --- the BMS acts first, on the frame sampled at the end of the previous
        // step. It is one step behind on purpose (see `crate::bms`), and it never
        // sees any of the ground truth computed below.
        if sensor_tick {
            if let Some(bms) = &mut self.bms {
                let pack_nominal_ah = cap_ah * f64::from(self.parallel);
                bms.update_estimate(&self.chem, dt, pack_nominal_ah, self.parallel);
            }
        }

        // --- passive balancing: a closed bleed switch is just a conductance across
        // the group node. Reading it mutates nothing, so this runs on probe steps too,
        // keeping the reported voltage consistent with the step that would follow.
        //
        // --- the step's buffers, borrowed out of the pack for the rest of the step so
        // that after the first step none of them costs an allocation. Borrowed field by
        // field rather than `mem::take`n the way `cell_src` is below, because unlike the
        // memo they carry nothing across the boundary and so never need putting back:
        // each is cleared by the code that fills it, on every arm (see [`StepScratch`]).
        // Destructuring is what keeps this compatible with the `&mut self.groups` loops
        // below — twelve disjoint field borrows, not one borrow of the pack.
        let StepScratch {
            group_src,
            bleed_g,
            heat_w,
            temps,
            thermal_scratch,
            v_group,
            temp_probe_k,
            step_src,
            split_acc,
            split_full,
            node_acc,
            node_full,
        } = &mut self.scratch;

        // Cleared on *both* arms: an empty `bleed_g` is how the rest of the step
        // reads "nothing bleeds", so a pack whose BMS was removed must not inherit
        // the last one's conductances. (`bleed_conductances` clears too; this is the
        // arm it does not run on.)
        bleed_g.clear();
        if let Some(bms) = &self.bms {
            bms.bleed_conductances(bleed_g);
        }
        let bleed_at = |g: usize| bleed_g.get(g).copied().unwrap_or(0.0);

        // --- start-of-step: per-cell and per-group Thévenin, then pack aggregate.
        // group_src[g] = (E_g, R_g); cell_src[g·parallel + k] = (E_k, R_k).
        //
        // `cell_src` is one flat buffer in the same series-major / parallel-minor
        // order the rest of the step uses, and it is *owned by the pack* — taken out
        // here and put back at the end of the step. Two reasons: it costs no
        // allocation at all after the first step, and (see [`SourceCache`]) when it
        // arrives warm it already holds this step's values, because the previous
        // step's reporting pass computed exactly `cell_source` over exactly this
        // state. Taking it by value also sidesteps borrowing `self` twice in the
        // loops below.
        let n_cells = series * parallel;
        let mut cell_src = std::mem::take(&mut self.src_cache).0;
        let warm = cell_src.len() == n_cells;
        // Taken out and handed back like `cell_src`. Sized here rather than at build so a
        // deserialized pack, which arrives with none, needs no special case.
        let mut hints = std::mem::take(&mut self.ocv_hints).0;
        if hints.len() != n_cells {
            hints.clear();
            hints.resize(n_cells, crate::ecm::TableHints::NONE);
        }
        if !warm {
            cell_src.clear();
            cell_src.reserve(n_cells);
        }
        // --- does this pack need the nonlinear solve at all?
        //
        // The whole iteration below branches on this one boolean and on nothing else.
        // A pack is homogeneous by construction — every cell is built from the single
        // `PackConfig::cell_model` — so the first cell answers for all of them, and the
        // sweep that would confirm it costs a traversal the linear path should not pay.
        // Debug builds pay it, on the `SourceCache` staleness assert's precedent: if a
        // future slice ever gives the config a per-position table, this fires rather
        // than quietly solving half a pack with the wrong method. An empty pack cannot
        // be built, and answering "linear" for one keeps `step`'s no-panic promise.
        let nonlinear = self
            .groups
            .first()
            .and_then(|g| g.cells.first())
            .is_some_and(|c| !c.model.is_linear());
        debug_assert!(
            self.groups
                .iter()
                .flat_map(|g| g.cells.iter())
                // i.e. every cell agrees with the first one about being linear.
                .all(|c| c.model.is_linear() != nonlinear),
            "mixed linear/nonlinear pack: `cell_model` is pack-wide, so this cannot \
             come from config"
        );
        // An external short is a shunt on the pack's aggregate Thévenin (see below).
        // Read once: it is a pure function of fault state, which no pass mutates.
        let g_ext = self.faults.external_short_conductance_s();

        // Refilled from scratch by every pass below (`group_src.clear()` heads the
        // aggregation), so what it arrives holding is never read. Cleared here anyway,
        // because "the first read is a clear" is a property of code further down that
        // a future edit could quietly take away.
        group_src.clear();

        // --- the end-of-step sources a linear pack solves against.
        //
        // Every cell's start-of-step source, moved to where that cell's terminal voltage
        // will be at the *end* of the step under whatever current the solve gives it (see
        // [`crate::ecm::step_source_shift`]). Solving the demand, the split, the bleed and
        // the shorts against these instead of the start-of-step line is backward Euler on
        // every coupling the cells have through their node, and it is what keeps a
        // parallel group or a voltage hold from over-correcting on a long step — which the
        // start-of-step line did from a few hundred seconds up, to 11 000 K at an hour.
        // See `docs/plans/end-of-step-split.md`.
        //
        // Filled before the loop rather than lazily inside it, so the memo (which holds
        // the `dt`-free line, and must) is fully populated first. A zero-length step
        // takes the start-of-step line through this guard rather than through
        // `exp(0) = 1` arithmetic, so a probe step solves exactly what it solved before.
        //
        // The decay per RC pair depends on the cell only through `soh_resistance`, so it
        // is recomputed only when that changes from one cell to the next: once per step
        // on a pack without aging, which is every pack the performance budget is
        // measured on.
        let implicit = !nonlinear && dt > 0.0;
        step_src.clear();
        if implicit {
            let mut decay_for = f64::NAN;
            let mut decays = [1.0; crate::ecm::MAX_RC_PAIRS];
            for (g_idx, group) in self.groups.iter().enumerate() {
                for (k, cell) in group.cells.iter().enumerate() {
                    let (e, r) = if warm {
                        let cached = cell_src[g_idx * parallel + k];
                        debug_assert_eq!(
                            (cached.0.to_bits(), cached.1.to_bits()),
                            {
                                let fresh = cell.model.source(
                                    &self.chem,
                                    cell.eff_r0_factor(),
                                    cell.eff_capacity_ah(cap_ah),
                                );
                                (fresh.0.to_bits(), fresh.1.to_bits())
                            },
                            "stale Thévenin memo at cell {g_idx}S{k}P"
                        );
                        cached
                    } else {
                        let fresh = cell.model.source_hinted(
                            &self.chem,
                            cell.eff_r0_factor(),
                            cell.eff_capacity_ah(cap_ah),
                            &mut hints[g_idx * parallel + k],
                        );
                        cell_src.push(fresh);
                        fresh
                    };
                    // The RC pairs' resistance multiplier: `soh_resistance`, and on a chemistry
                    // that opts in, `R0`'s temperature ratio at this cell's start-of-step
                    // state (`[r0] rc_t_ref_k`). The memo below keys on its bits, so a pack
                    // whose cells sit at different temperatures recomputes per cell.
                    let soh_r = cell
                        .model
                        .rc_resistance_multiplier(&self.chem, cell.aging.resistance_multiplier());
                    if soh_r.to_bits() != decay_for.to_bits() {
                        decays = rc_decays(&self.chem, soh_r, dt);
                        decay_for = soh_r;
                    }
                    // The memo must be what a recompute would give, bit for bit — the
                    // `SourceCache` staleness assert's precedent. A perturbation that
                    // stopped the memo refreshing reddened nothing in the suite without
                    // this: the only packs whose cells differ in `soh_resistance` are aged
                    // ones, and no test compares an aged pack's split to an exact answer.
                    debug_assert!(
                        decays
                            .iter()
                            .zip(rc_decays(&self.chem, soh_r, dt).iter())
                            .all(|(a, b)| a.to_bits() == b.to_bits()),
                        "stale RC decay memo at cell {g_idx}S{k}P"
                    );
                    let (de, dr) = cell.model.step_source_shift(
                        &self.chem,
                        &decays,
                        soh_r,
                        cell.eff_capacity_ah(cap_ah),
                        dt,
                        &mut hints[g_idx * parallel + k],
                    );
                    step_src.push((e + de, r + dr));
                }
            }
        }
        // --- where a single-particle pack's first pass linearizes.
        //
        // Every later pass aggregates from tangents its probes took on the *end-of-step*
        // curve (see [`crate::spm::probe_at`]), and the fixed point is that curve's. The
        // first pass's line is the one exception: the memo holds a `dt`-free tangent to
        // the start-of-step curve, and a first pass whose residual already sits inside
        // `SOLVE_TOL_V` is accepted as it stands — so a small circulation was split on the
        // start-of-step line, which is explicit Euler, and grew. Measured on a scattered
        // 1S3P LG M50 at rest with one-hour steps: rounding-level branch currents growing
        // about fivefold a step (1.5e-14 → 1.9e-12 A in six), bounded only where the
        // residual finally crossed the tolerance. So on a step where time passes the first
        // pass starts from each cell's end-of-step tangent at the current it last carried,
        // held here — in the buffer a linear pack's end-of-step sources use, which a
        // nonlinear pack otherwise leaves empty — and never in the memo.
        //
        // Not for the `Dfn`: its probe is a coupled nonlinear solve per cell, and the
        // tangent it stores is already one its last end-of-step solve took.
        let seeded = nonlinear
            && dt > 0.0
            && self
                .groups
                .iter()
                .any(|g| g.cells.iter().any(|c| c.model.seeds_first_pass()));
        if seeded {
            for group in &self.groups {
                for cell in &group.cells {
                    step_src.push(cell.model.first_pass_tangent(
                        &self.chem,
                        cell.eff_r0_factor(),
                        cell.eff_capacity_ah(cap_ah),
                        dt,
                    ));
                }
            }
        }

        // Scratch for the nonlinear iteration: the tangents pass *n* aggregates from, the
        // ones its probes just took (which become pass *n+1*'s after the swap below), and
        // the currents pass *n* assigned. All stay empty — and therefore unallocated — on
        // a linear pack, and none is ever written into `cell_src`: an in-flight iterate is
        // exactly what [`SourceCache`]'s invariant excludes.
        //
        // Two tangent buffers rather than one because the pass's *aggregation source* has
        // to survive the probes: the converged pass reports and advances from the line it
        // aggregated, not from the fresher line its own probes took at the currents that
        // line predicted. Writing the probes back in place would silently swap those two.
        // A power or voltage demand's probes are held to each cell's valid range: those are
        // the demands whose current the engine, not the caller, chooses. See
        // [`crate::spm::probe_at`] and [`crate::dfn::probe_at`].
        let hold_to_range = matches!(demand, Demand::Power(_) | Demand::Voltage(_));
        // The same two demands have their *committed* current held to the range the cells
        // can carry, not only their probes (see `pack_current_window`). A held probe
        // reads the curve at the range's edge, but the current the split hands a cell is
        // still `(E_k − V)/R_k` off the pass's lines, and for a `Dfn` a step committed out
        // there is a Newton that did not converge on a state that does not conserve
        // lithium: a scattered 1S3P held at 2.5 V for one hour committed −12.8 / +10.1 /
        // +9.9 A to cells that can carry about ±3 A. Not under an external short, whose
        // current rides on the load's and would need its own mapping.
        let hold_window = hold_to_range && nonlinear && dt > 0.0 && g_ext == 0.0;
        let mut tangent: Vec<(f64, f64)> = Vec::new();
        let mut probed: Vec<(f64, f64)> = Vec::new();
        let mut i_cell: Vec<f64> = Vec::new();
        let mut flags = EventFlags::empty();
        let mut solve_iterations: u32 = 0;
        // The last *accepted* pass, which the damping line-search below backtracks
        // towards and measures against. `residual_prev` starts infinite so that the
        // first pass — which has nothing to improve on — is accepted whatever it
        // produces; the two currents are not read until a second pass exists, and a
        // linear pack never reads any of the three.
        let mut residual_prev = f64::INFINITY;
        let mut i_g_prev = 0.0_f64;
        let mut i_short_prev = 0.0;
        // The bounds protection has revealed so far this step, as `[lo, hi]` of load
        // current: a pass whose current it moved shows where its allowance ends. The
        // allowance does not depend on the iterate (see the damping comment below), so a
        // bound once revealed holds for every later pass of the step. Read only by the
        // trial score, which cannot call protection itself: it mutates the BMS.
        let mut prot_lo = f64::NEG_INFINITY;
        let mut prot_hi = f64::INFINITY;
        let mut trial_src: Vec<(f64, f64)> = Vec::new();
        // The bracket on the next pass's step `g = Î − I` (see the damping search below):
        // the latest pack current \[A\] tried with `g > 0` and with `g < 0`, each with the
        // `g` \[A\] regula falsi weighs it by (halved by the Illinois rule when it is
        // retained twice running). Carried across passes; empty on a zero-length step.
        let mut br_pos: Option<(f64, f64)> = None;
        let mut br_neg: Option<(f64, f64)> = None;
        let mut br_last_side = 0_i8;
        let mut br_bisect = false;
        // Whether the pass loop below gave up at its cap, which is the one exit the split
        // fallback after it answers.
        let mut capped = false;
        split_acc.clear();
        node_acc.clear();

        // --- the pack current solve.
        //
        // One pass is the closed form Phase 1 shipped: per-cell Thévenin, parallel and
        // series aggregation, the external-short transform, the demand solve, and
        // protection. On a linear pack that pass is the exact answer and the loop
        // exits, having done bit-for-bit the arithmetic it did before this slice.
        //
        // A nonlinear cell's source is only a *tangent*, true where it was taken, so
        // each further pass re-takes every tangent at the current the previous pass
        // assigned and solves again. The fixed point — every tangent taken at the
        // current it predicts — is the nonlinear solution, and it is reached in a
        // single loop rather than a nested one because the linearization moves the
        // whole pack at once. Note protection sits *inside* the loop deliberately: a
        // derated or interrupted current is a different operating point, and the
        // tangents have to be taken where the cells actually end up. That includes an
        // open contactor, which is not a shortcut out — at `i_g = 0` an imbalanced
        // group still redistributes internally, and those cell currents are nonzero.
        let (i_g, i_external_short_a, prot_flags) = loop {
            group_src.clear();
            for (g_idx, group) in self.groups.iter().enumerate() {
                // Σ 1/R_k, plus the bleed conductance if this group is balancing, plus any
                // cell's internal-short leakage. Note that both enter the *denominator
                // only*: they draw current out of the node without contributing any EMF.
                // A healthy cell's `shunt_g` is exactly `0.0`, and `g > 0` always, so
                // `g + 0.0 == g` bit-for-bit — an unshorted pack solves exactly the
                // arithmetic it solved before faults existed.
                let mut sum_g = bleed_at(g_idx);
                let mut sum_eg = 0.0; // Σ E_k/R_k
                for (k, cell) in group.cells.iter().enumerate() {
                    let (e, r) = if solve_iterations > 0 {
                        // Pass two onwards: the tangents re-taken at the end of the
                        // previous pass. Never the memo — see [`SourceCache`].
                        tangent[g_idx * parallel + k]
                    } else if implicit {
                        // Filled above, memo checked there.
                        step_src[g_idx * parallel + k]
                    } else if seeded {
                        // Filled above. The memo is still kept current on a seeded pass,
                        // since everything after the solve indexes it.
                        if !warm {
                            cell_src.push(cell.model.source(
                                &self.chem,
                                cell.eff_r0_factor(),
                                cell.eff_capacity_ah(cap_ah),
                            ));
                        }
                        step_src[g_idx * parallel + k]
                    } else if warm {
                        let cached = cell_src[g_idx * parallel + k];
                        // The memo must be bit-for-bit what a recompute would give. In
                        // debug builds it is checked, every cell, every step — which makes
                        // every test in the suite a staleness check, and is the guard that
                        // pays for `SourceCache`'s always-equal `PartialEq`.
                        debug_assert_eq!(
                            (cached.0.to_bits(), cached.1.to_bits()),
                            {
                                let fresh = cell.model.source(
                                    &self.chem,
                                    cell.eff_r0_factor(),
                                    cell.eff_capacity_ah(cap_ah),
                                );
                                (fresh.0.to_bits(), fresh.1.to_bits())
                            },
                            "stale Thévenin memo at cell {g_idx}S{k}P"
                        );
                        cached
                    } else {
                        let fresh = cell.model.source(
                            &self.chem,
                            cell.eff_r0_factor(),
                            cell.eff_capacity_ah(cap_ah),
                        );
                        cell_src.push(fresh);
                        fresh
                    };
                    let g = 1.0 / r;
                    sum_g += g + cell.shunt_g;
                    sum_eg += e * g;
                }
                group_src.push((sum_eg / sum_g, 1.0 / sum_g));
            }
            // Series aggregate: same current through every group; voltages add.
            let e_pack: f64 = group_src.iter().map(|&(e, _)| e).sum();
            let r_pack: f64 = group_src.iter().map(|&(_, r)| r).sum();

            // --- an external short sits across the load-side terminals, downstream of the
            // contactor (see [`crate::faults`]). It is a shunt on the pack's aggregate
            // Thévenin, so the *load* solves against the transformed source and the short
            // takes whatever the resulting terminal voltage gives it. Every demand variant
            // stays closed form, and `E' − i_load·R'` is identically the terminal voltage
            // `E_pack − i_g·R_pack` that the total current produces — the two views of the
            // same node agree by construction, which is what keeps the energy balance
            // exact.
            let (e_load, r_load) = if g_ext > 0.0 {
                let denom = 1.0 + r_pack * g_ext;
                (e_pack / denom, r_pack / denom)
            } else {
                (e_pack, r_pack)
            };

            // --- solve the single load current (shared by every series group), then let
            // protection derate or interrupt it. Clamping the *solved current* rather
            // than the demand itself means every demand variant — including `Power` and
            // `Voltage` — is protected by the same code, and the solve stays closed form.
            let i_req_raw = solve_current(demand, e_load, r_load);
            // --- a voltage or power demand's current, held to the range every cell can
            // carry over the step (see `pack_window` below). Clamped **before** protection,
            // so protection still has the last word: the range contains zero whenever it
            // is used, and protection only ever moves a current towards zero, so what it
            // passes stays inside. `window_clipped` is this pass's verdict on whether the
            // range, and not the demand, decided the current — a demand the cells cannot
            // meet inside it.
            let pack_window = if hold_window {
                let lines: &[(f64, f64)] = if solve_iterations > 0 {
                    &tangent
                } else if seeded {
                    step_src
                } else {
                    &cell_src
                };
                pack_current_window(&self.groups, &self.chem, lines, group_src, cap_ah, dt)
            } else {
                None
            };
            let i_req = pack_window.map_or(i_req_raw, |(lo, hi)| i_req_raw.clamp(lo, hi));
            let window_clipped = i_req.to_bits() != i_req_raw.to_bits();
            // Protection's verdict belongs to *this* pass and is carried out of the
            // loop by whichever pass breaks — deliberately a fresh binding rather than
            // an accumulator, because a transient `OC` on an intermediate iterate that
            // the converged current does not exceed would otherwise stick, and the step
            // would report an over-current that never happened. Latching is unaffected:
            // `apply_protection`'s hard trips read the sensor frame, not the iterate, so
            // they answer the same on every pass.
            let mut prot_flags = EventFlags::empty();
            let i_load = match (&mut self.bms, sensor_tick) {
                (Some(bms), true) => {
                    let pack_ah = cap_ah * f64::from(self.parallel);
                    let (i_allowed, protection_flags) =
                        bms.apply_protection(&self.chem, i_req, pack_ah);
                    prot_flags = protection_flags;
                    i_allowed
                }
                // A latched contactor keeps the pack open even on a probe step, where the
                // BMS does not otherwise run: an open contactor is a state, not an event.
                (Some(bms), false) if bms.contactor_open() => 0.0,
                _ => i_req,
            };

            // --- total pack current: what the load was allowed, plus what the short takes.
            // Protection can derate the load but cannot derate a short, which is precisely
            // the lesson — the only thing that stops an external short is opening the
            // contactor, and that disconnects load and short together.
            let mut i_short_full = 0.0;
            let mut i_g_full = i_load;
            let contactor_open = self.bms.as_ref().is_some_and(Bms::contactor_open);
            if contactor_open {
                i_g_full = 0.0;
            } else if g_ext > 0.0 {
                i_short_full = (e_load - i_load * r_load) * g_ext;
                i_g_full += i_short_full;
            }
            // The range decided this pass's current only if protection did not then move
            // it further — a derate is protection's verdict and carries its own flags.
            let window_decided = window_clipped && i_g_full.to_bits() == i_req.to_bits();
            // A power past what this pass's line can give is answered with the line's
            // maximum-power point; unless protection then moved it, that is the demand not
            // met, and a solve that converges there has converged on the cells' maximum
            // power, not on the demand.
            let power_decided = dt > 0.0
                && power_past_reach(demand, e_load, r_load)
                && i_load.to_bits() == i_req.to_bits();
            if i_load > i_req {
                prot_lo = prot_lo.max(i_load);
            } else if i_load < i_req {
                prot_hi = prot_hi.min(i_load);
            }
            solve_iterations += 1;
            if !nonlinear {
                break (i_g_full, i_short_full, prot_flags);
            }

            // --- how far is this pass's answer from the physics it linearized?
            //
            // The solve hands every cell a current; the cell's *true* curve says what
            // voltage it would hold there. Where those disagree, the group node voltage
            // is a linear extrapolation of a curve, and the gap is exactly the error.
            // At the fixed point each tangent is taken where it is evaluated and the
            // gap closes to nothing.
            let src: &[(f64, f64)] = if solve_iterations == 1 {
                if seeded {
                    step_src
                } else {
                    &cell_src
                }
            } else {
                &tangent
            };

            // --- the damping line-search, which is what makes the loop above an
            // iteration rather than a runaway (see `DAMPING_ATTEMPTS`).
            //
            // The full step is tried first and, where it reduces the residual, taken
            // exactly — so a converging solve pays one comparison per pass and nothing
            // else, and every trajectory in the suite that never backtracks is
            // bit-for-bit what it was. Where the full step makes things *worse*, the
            // trial current is walked back towards the last accepted one by halving
            // until it does not — unless a **bracket** is known, below.
            //
            // # The bracket: where the next step changes sign
            // On a step with time in it every trial is scored on `g = Î − I`, the step the
            // next pass would take from it (see the score below), and `g` changes sign
            // across the answer: a met demand, a smooth maximum-power point, and a corner
            // in a cell's curve where the power peaks. Once trials of both signs are known,
            // halving towards the last current is the wrong search — measured, it crawled
            // at ~0.47 a pass up a steep maximum-power knee, never settled on a corner, and
            // on a `Dfn` asked for 10.7 W crept upward 5 mA a pass from 1.64 A because every
            // halved trial landed where `|g|` first *rises* before it falls. So the attempts
            // after the full step narrow the bracket instead: regula falsi, with the
            // Illinois rule, and a bisection whenever a trial failed to halve it. A trial
            // inside the bracket lies between two currents already tried, each of which
            // lay between currents protection passed, so the argument below still holds;
            // it is no longer a convex combination of *this pass's* two ends, which is why
            // the assertion after the loop exempts it. See `docs/plans/spm-pack-window.md`.
            //
            // As in [`crate::dfn`]'s Newton, the halving happens at the *top* of each
            // attempt rather than the bottom. That is what keeps `i_cell`, `probed` and
            // `residual_v` describing the same current when the search gives up: a
            // search that halved on the way out would leave those three belonging to a
            // step twice the size of the one taken, and the reporting pass below —
            // which re-derives `i_k` from the accepted `i_g` and asserts it matches
            // `i_cell` — would fire.
            //
            // # Damping after protection cannot un-refuse a refused current
            // The trial is a convex combination of two currents protection already
            // passed, and `apply_protection`'s *allowance* does not depend on the
            // iterate — its limits come from the chemistry and the pack's capacity, and
            // its hard trips read the sensor frame. So both endpoints lie in one
            // interval and every point between them does too. A latched contactor is
            // the degenerate case and behaves: both endpoints are exactly `0.0`, so
            // every trial is exactly `0.0`. The same argument carries the short, which
            // is affine in `i_load` and so rides the same combination.
            //
            // # Where the pack current does not move: the split is damped instead
            // Under a current or rest demand the pack current is the caller's, so every trial
            // above is the pass's own current and splits it the same way: the search had
            // nothing to shorten, evaluated one split `DAMPING_ATTEMPTS` times and took it.
            // The loop was undamped there, and measured, a mismatched `Dfn` pair at one-hour
            // steps went from 0.74 V to 1.7e5 V in nine passes and committed NaN; a sweep
            // found the same on 32 of 100 parallel `Dfn` runs (`docs/plans/dfn-split-nan.md`).
            // So where this pass's current is the last accepted one, bit for bit, the attempts
            // after the full step walk every cell's current, and each group's node voltage,
            // back towards the last accepted pass's: `i(λ) = i_acc + λ·(i_full − i_acc)`.
            // Each end sums to the group current less a leakage linear in the node, so every
            // blend conserves charge; at `λ = 0` its residual is the last accepted pass's
            // exactly, and to first order every cell's gap shrinks by `1 − λ`. An accepted
            // blend is written back as lines through it below. A group of one cell has no
            // split: its blends are its full step, so it would only stall where it used to
            // re-probe.
            let damp_split = solve_iterations > 1
                && parallel > 1
                && dt > 0.0
                && g_ext == 0.0
                && i_g_full.to_bits() == i_g_prev.to_bits()
                && split_acc.len() == n_cells;
            if damp_split {
                split_full.clear();
                node_full.clear();
            }
            let mut lambda = 1.0;
            let mut i_g = i_g_full;
            let mut i_external_short_a = i_short_full;
            let mut residual_v = f64::INFINITY;
            let mut bracketed = false;
            let mut improved = false;
            for attempt in 0..DAMPING_ATTEMPTS {
                let blend = damp_split && attempt > 0;
                let mut narrowing = false;
                if attempt > 0 {
                    let bracket = match (br_pos, br_neg) {
                        (Some(a), Some(b)) if i_g_full != i_g_prev => Some((a, b)),
                        _ => None,
                    };
                    if let Some(((a, ga), (b, gb))) = bracket {
                        let c = if br_bisect {
                            0.5 * (a + b)
                        } else {
                            (a * gb - b * ga) / (gb - ga)
                        };
                        lambda = (c - i_g_prev) / (i_g_full - i_g_prev);
                        bracketed = true;
                        i_g = c;
                    } else {
                        lambda *= 0.5;
                        i_g = i_g_prev + lambda * (i_g_full - i_g_prev);
                    }
                    i_external_short_a = i_short_prev + lambda * (i_short_full - i_short_prev);
                    // The last accepted current may lie outside this pass's range (the
                    // lines moved), so the trial is held to it too. Zero is in the range
                    // and protection passed both ends, so the held trial stays between
                    // zero and a passed current, which protection passes. No external
                    // short reaches here (see `hold_window`), so the short stays `0`.
                    // What this buys is the statement "a held step is committed inside
                    // this pass's range" by construction; no case measured needed it (P5
                    // in the plan note turns nothing red), because a held pass's range
                    // barely moves between passes.
                    if let Some((lo, hi)) = pack_window {
                        i_g = i_g.clamp(lo, hi);
                    }
                }
                i_cell.clear();
                probed.clear();
                residual_v = 0.0_f64;
                for (g_idx, group) in self.groups.iter().enumerate() {
                    let (e_gv, r_gv) = group_src[g_idx];
                    let v_node = if blend {
                        node_acc[g_idx] + lambda * (node_full[g_idx] - node_acc[g_idx])
                    } else {
                        e_gv - i_g * r_gv
                    };
                    if damp_split && attempt == 0 {
                        node_full.push(v_node);
                    }
                    for (k, cell) in group.cells.iter().enumerate() {
                        let j = g_idx * parallel + k;
                        let (e_k, r_k) = src[j];
                        let i_k = if blend {
                            split_acc[j] + lambda * (split_full[j] - split_acc[j])
                        } else {
                            (e_k - v_node) / r_k
                        };
                        if damp_split && attempt == 0 {
                            split_full.push(i_k);
                        }
                        // One evaluation of the cell's curve, answering both questions
                        // this attempt has: where the curve is (the residual) and where
                        // it is going (the next pass's tangent). Asking separately would
                        // evaluate twice, and for a DFN an evaluation is a nonlinear
                        // solve — see [`CellModel::probe_at`]. The tangent is kept even
                        // on the pass that turns out to converge, where it is then
                        // discarded; that costs a single-particle cell two table-lookup
                        // voltage evaluations per cell and a DFN one Jacobian
                        // factorisation it was doing anyway.
                        let (v_k, line_k) = cell.model.probe_at(
                            &self.chem,
                            cell.eff_r0_factor(),
                            cell.eff_capacity_ah(cap_ah),
                            i_k,
                            dt,
                            hold_to_range,
                        );
                        probed.push(line_k);
                        let gap = (v_k - v_node).abs();
                        // The NaN arm is not defensive noise: `f64::max` *discards* a
                        // NaN in favour of the other operand, so a pack driven somewhere
                        // pathological would report a converged solve over a state that
                        // has none. Letting NaN win instead keeps the search backtracking
                        // and, if that never helps, runs the solve to its cap and raises
                        // `SOLVE_UNCONVERGED`, which is the true statement.
                        if gap > residual_v || gap.is_nan() {
                            residual_v = gap;
                        }
                        i_cell.push(i_k);
                    }
                }
                // --- the demand term: the step the next pass would take from this trial.
                //
                // The split gap above says whether each cell's curve agrees with the node;
                // it cannot say whether the demand is met, because it is measured on the
                // tangents the *last* probe took, so a trial a small `λ` from that probe
                // scores near zero whatever the demand says. Measured on a `Dfn`, the search
                // stopped there and called it converged — a 1S1P held at 3.393 V for an
                // hour reported 4.127 V — and once one tiny step was accepted no real step
                // could beat it. (`docs/plans/dfn-long-step-holds.md`.)
                //
                // But this trial's probes already hold the tangents the next pass would
                // aggregate. Aggregating them exactly as the pass above does — groups,
                // series sum, the short's transform, the demand solve, the range, and the
                // bounds protection has revealed (it cannot be called here: it mutates the
                // BMS) — gives `Î`, the current the next pass would commit, bit for bit
                // wherever protection binds at no new bound (R9 in
                // `docs/plans/spm-pack-window.md`: 0 mismatches over the sweep and the short
                // runs, 10 over a protection sweep, all passes that met a latched rung for
                // the first time). The term is `|Î − I|·R′`, the next step in volts. It is
                // zero exactly at a fixed point: a met demand, or, for a power past reach,
                // the cells' own maximum-power point. So it has no trivial minimum, and —
                // unlike the miss against this pass's own line that it replaced, which cycled
                // an unmet power between three passes and landed wherever the cap fell — no
                // bias against the step towards the answer.
                //
                // With a bracket (see the search above) the answer is within its width `w`
                // of the trial, so the term is `R′·min(|Î − I|, w)`: at a corner `|Î − I|`
                // never shrinks, and it is the bracket that closes. A trial's sign is filed
                // into the bracket only when the demand term outweighs the split gap: a
                // parallel pack's `Î` rides on a split still settling, and a sign decided by
                // that was measured to collapse a 4S2P's bracket onto a point that was not
                // the answer. A current demand without a short gives `Î = I` exactly, so the
                // term is `0.0` and the score is what it always was; a zero-length step does
                // not compute it.
                if dt > 0.0 {
                    trial_src.clear();
                    let mut idx = 0;
                    for (g_idx, group) in self.groups.iter().enumerate() {
                        let mut sum_g = bleed_at(g_idx);
                        let mut sum_eg = 0.0;
                        for cell in &group.cells {
                            let (e, r) = probed[idx];
                            idx += 1;
                            let g = 1.0 / r;
                            sum_g += g + cell.shunt_g;
                            sum_eg += e * g;
                        }
                        trial_src.push((sum_eg / sum_g, 1.0 / sum_g));
                    }
                    let e_next: f64 = trial_src.iter().map(|&(e, _)| e).sum();
                    let r_next: f64 = trial_src.iter().map(|&(_, r)| r).sum();
                    let (e_load_next, r_load_next) = if g_ext > 0.0 {
                        let denom = 1.0 + r_next * g_ext;
                        (e_next / denom, r_next / denom)
                    } else {
                        (e_next, r_next)
                    };
                    let mut i_hat = solve_current(demand, e_load_next, r_load_next);
                    if hold_window {
                        if let Some((lo, hi)) = pack_current_window(
                            &self.groups,
                            &self.chem,
                            &probed,
                            &trial_src,
                            cap_ah,
                            dt,
                        ) {
                            i_hat = i_hat.clamp(lo, hi);
                        }
                    }
                    if i_hat > prot_hi {
                        i_hat = prot_hi;
                    } else if i_hat < prot_lo {
                        i_hat = prot_lo;
                    }
                    if contactor_open {
                        i_hat = 0.0;
                    } else if g_ext > 0.0 {
                        i_hat += (e_load_next - i_hat * r_load_next) * g_ext;
                    }
                    // File the trial into the bracket: replace the endpoint of its own sign
                    // if it lies strictly inside, halve the other's weight if that side was
                    // kept last time too (Illinois), and ask for a bisection next if the
                    // bracket did not at least halve. Outside a formed bracket it is ignored:
                    // a sign there means another root, not a narrower one.
                    let g_t = i_hat - i_g;
                    let mut reach = g_t.abs();
                    if g_t != 0.0 && reach * r_next > residual_v {
                        let (same, other) = if g_t > 0.0 {
                            (&mut br_pos, br_neg)
                        } else {
                            (&mut br_neg, br_pos)
                        };
                        let side = if g_t > 0.0 { 1_i8 } else { -1_i8 };
                        match other {
                            Some((o, _)) => {
                                let s = same.map_or(o, |(p, _)| p);
                                let inside = same.is_none() || (i_g - s) * (i_g - o) < 0.0;
                                if inside {
                                    let formed = same.is_some();
                                    let w_before = (s - o).abs();
                                    *same = Some((i_g, g_t));
                                    let w = (i_g - o).abs();
                                    if br_last_side == side {
                                        let halve =
                                            |x: Option<(f64, f64)>| x.map(|(i, g)| (i, 0.5 * g));
                                        if side > 0 {
                                            br_neg = halve(br_neg);
                                        } else {
                                            br_pos = halve(br_pos);
                                        }
                                    }
                                    br_last_side = side;
                                    br_bisect = formed && w > 0.5 * w_before;
                                    reach = reach.min(w);
                                }
                            }
                            None => *same = Some((i_g, g_t)),
                        }
                    }
                    // Compared by bits, not by subtracting: `0 × ∞` is NaN, and NaN wins the
                    // score, so a degenerate `R′` would backtrack a met current demand.
                    let d = if i_hat.to_bits() == i_g.to_bits() {
                        0.0
                    } else {
                        reach * r_next
                    };
                    let gap = residual_v;
                    if d > residual_v || d.is_nan() {
                        residual_v = d;
                    }
                    // While the bracket, not the split, is what keeps the score up, the
                    // search keeps narrowing inside this pass rather than ending it: new
                    // lines would not help, and a corner needs ~30 halvings from a bracket
                    // as wide as the jump in `Î` across it.
                    narrowing = reach < g_t.abs() && d > gap && d > SOLVE_TOL_V;
                }
                // The first pass is accepted whatever it produces: there is no earlier
                // residual for it to beat, and refusing it would leave the solve with no
                // iterate at all. Thereafter an attempt has to be a strict improvement, and
                // a non-finite residual can never be one, so a pass that produces one
                // always backtracks. That makes the accepted residuals a decreasing
                // sequence except where the search runs out of attempts, when the smallest
                // step is taken anyway (below).
                if (solve_iterations == 1 || (residual_v.is_finite() && residual_v < residual_prev))
                    && !narrowing
                {
                    improved = true;
                    break;
                }
                // Whether or not the search succeeds, the smallest step it tried is the
                // one taken — `dfn::solve`'s rule, for its reason: the next pass's
                // residual is what decides whether that was recoverable.
            }
            debug_assert!(
                solve_iterations == 1 || bracketed || (0.0..=1.0).contains(&lambda),
                "damping produced λ = {lambda}, which is not a convex combination of the \
                 last accepted current and this pass's; the argument that damping cannot \
                 defeat protection rests on it being one"
            );
            // Where no blend improved on the last accepted pass, the smallest step is **not**
            // taken: the pack current is fixed, so the next pass would re-take the same
            // tangents and fail the same way to the cap, and measured, a cell past the `Dfn`'s
            // rate limit answered a finite current with NaN, which the smallest step would have
            // carried into every later pass. The split stays the last accepted one (`λ = 0`)
            // and the loop stops there, unconverged.
            let stalled = damp_split && !improved;
            if stalled {
                lambda = 0.0;
                i_cell.clear();
                i_cell.extend_from_slice(split_acc);
                residual_v = residual_prev;
            }
            // A blended split lies on no line this pass aggregated, so it is written back as
            // lines through it, `(V + i·R, R)` with `R` the cell's tangent, and re-derived from
            // their node by the reporting pass's own expression — the settle's write-back
            // below, and the identity the reporting pass asserts.
            if damp_split && lambda < 1.0 {
                for (g_idx, group) in self.groups.iter().enumerate() {
                    let base = g_idx * parallel;
                    // Not `0 × (V_full − V_acc)` on a stall: the full step's node may be NaN.
                    let v = if stalled {
                        node_acc[g_idx]
                    } else {
                        node_acc[g_idx] + lambda * (node_full[g_idx] - node_acc[g_idx])
                    };
                    let mut sum_g = bleed_at(g_idx);
                    let mut sum_eg = 0.0;
                    for (k, cell) in group.cells.iter().enumerate() {
                        let r = tangent[base + k].1;
                        let e = v + i_cell[base + k] * r;
                        tangent[base + k] = (e, r);
                        let g = 1.0 / r;
                        sum_g += g + cell.shunt_g;
                        sum_eg += e * g;
                    }
                    group_src[g_idx] = (sum_eg / sum_g, 1.0 / sum_g);
                    let (e_gv, r_gv) = group_src[g_idx];
                    let v_node = e_gv - i_g * r_gv;
                    for k in 0..parallel {
                        let (e, r) = tangent[base + k];
                        i_cell[base + k] = (e - v_node) / r;
                    }
                }
            }
            // The accepted pass, for the next pass's blend to start from.
            split_acc.clear();
            split_acc.extend_from_slice(&i_cell);
            node_acc.clear();
            node_acc.extend(group_src.iter().map(|&(e_gv, r_gv)| e_gv - i_g * r_gv));
            residual_prev = residual_v;
            i_g_prev = i_g;
            i_short_prev = i_external_short_a;

            if residual_v <= SOLVE_TOL_V {
                // Converged on the range's edge rather than on the demand: the cells
                // cannot meet it inside the range over this step, which is what the flag
                // says. The `Spm`'s held probes reach the same verdict by never
                // converging; here the edge is a fixed point, so it has to be said.
                if window_decided || power_decided {
                    flags |= EventFlags::SOLVE_UNCONVERGED;
                }
                break (i_g, i_external_short_a, prot_flags);
            }
            if solve_iterations >= SOLVE_ITER_CAP || stalled {
                capped = true;
                break (i_g, i_external_short_a, prot_flags);
            }

            // The tangents the probes above took, where this pass put each cell, become
            // what the next pass aggregates from.
            std::mem::swap(&mut tangent, &mut probed);
        };
        flags |= prot_flags;

        // --- the split, settled where the pass loop could not settle it.
        //
        // Under a current or rest demand the pack current is the caller's, so every
        // damped trial above splits the *same* group current the same way: the search
        // can shorten no step that matters, and a split that cycles between passes cycles
        // to the cap. Measured on a scattered 1S3P single-particle pack driven past
        // empty at 3 C with one-minute steps: two cells swapping between −0.1 and 36 A
        // pass after pass, then circulating billions of amps (`docs/plans/porous-reversal.md`).
        //
        // But each cell's curve is strictly decreasing in its current, so each group's
        // shared node voltage is the root of one decreasing scalar function — the sum of
        // the currents its cells carry at that voltage, less the group current — and a
        // bracketed search finds it whatever the curves' bends. Run only where the loop
        // gave up, so every step that converges is untouched, bit for bit; its answer is
        // written back as the lines the reporting pass reads (`(V + i·R, R)` with `R`
        // the cell's own tangent there), so everything below sees an ordinary converged
        // split. Not under an external short, whose current rides on the node voltages
        // and would need a third, outer search.
        // Not on a pack with a `Dfn` cell: where that model's solve fails — the
        // electrolyte's own limit, which its reversal does not cover (ROADMAP H8) — its
        // curve is not monotone, so the search's premise fails, and each of its evaluations
        // is a coupled nonlinear solve. Measured, it settled none of the `Dfn` steps it was
        // tried on and multiplied their cost; the `Dfn` groups driven past empty that this
        // slice measured converge without it.
        // Checked last, so a step that converged pays nothing for the scan.
        let mut settled = false;
        if capped
            && nonlinear
            && dt > 0.0
            && g_ext == 0.0
            && matches!(demand, Demand::Current(_) | Demand::Rest)
            && solve_iterations > 1
            && !self.groups.iter().any(|g| {
                g.cells
                    .iter()
                    .any(|c| matches!(c.model, crate::ecm::CellModel::Dfn(_)))
            })
        {
            // Every group is settled into `probed` first — the last pass's probes, which
            // nothing after the loop reads — and committed only if all of them settle, so
            // a search that fails leaves the loop's answer exactly as it was.
            settled = true;
            for (g_idx, group) in self.groups.iter().enumerate() {
                let base = g_idx * parallel;
                let g_leak = bleed_at(g_idx) + group.cells.iter().map(|c| c.shunt_g).sum::<f64>();
                // Seeded from the split the previous step committed, not from the loop's
                // last pass: a split that cycled to the cap can be billions of amps out,
                // and a search started there starts where no cell's curve was ever
                // evaluated. A pack that has never stepped seeds an even share.
                let prev = &self.cell_currents.0;
                let seed = |k: usize| {
                    if prev.len() == n_cells && prev[base + k].is_finite() {
                        prev[base + k]
                    } else {
                        i_g / parallel as f64
                    }
                };
                if !settle_group(
                    &group.cells,
                    &self.chem,
                    cap_ah,
                    dt,
                    i_g,
                    g_leak,
                    seed,
                    &mut probed[base..base + parallel],
                ) {
                    settled = false;
                    break;
                }
            }
            if settled {
                tangent.copy_from_slice(&probed);
                // Re-aggregate exactly as a pass does, so the reporting pass's node is the
                // settled one, and re-derive each current from that node by the reporting
                // pass's own expression — the identity its assert checks.
                for (g_idx, group) in self.groups.iter().enumerate() {
                    let base = g_idx * parallel;
                    let mut sum_g = bleed_at(g_idx);
                    let mut sum_eg = 0.0;
                    for (k, cell) in group.cells.iter().enumerate() {
                        let (e, r) = tangent[base + k];
                        let g = 1.0 / r;
                        sum_g += g + cell.shunt_g;
                        sum_eg += e * g;
                    }
                    group_src[g_idx] = (sum_eg / sum_g, 1.0 / sum_g);
                    let (e_gv, r_gv) = group_src[g_idx];
                    let v_node = e_gv - i_g * r_gv;
                    for k in 0..parallel {
                        let (e, r) = tangent[base + k];
                        i_cell[base + k] = (e - v_node) / r;
                    }
                }
            }
        }

        if capped && !settled {
            flags |= EventFlags::SOLVE_UNCONVERGED;
        }
        // --- did this step land anywhere a client can use?
        //
        // Both demands that name a *load* ask it, and the reasoning is in
        // [`EventFlags::OPERATING_POINT_OUT_OF_WINDOW`]. [`Demand::Voltage`] cannot:
        // it was clamped into this same window above, and a hold that lands where it
        // was told is not news. [`Demand::Rest`] deliberately does not either — a
        // rested pack below `v_min` is a reversed cell, and
        // [`EventFlags::SOC_CLAMPED_LOW`] already reports exactly that state.
        //
        // The predicate itself lives in the per-cell loop below, on each group's own
        // node voltage rather than on the series sum, because the sum cannot see
        // imbalance: one group at 2.4 V and another at 3.4 V average to a perfectly
        // in-window 2.9 V. That mattered little while only [`Demand::Power`] asked —
        // an engine-chosen operating point misses the window by orders of magnitude,
        // not by a scatter's worth — and matters a great deal now that an ordinary
        // current demand asks it too, which is precisely the regime a pack layer
        // exists to represent.
        //
        // Read from the converged solve rather than from `v_terminal` below, which is
        // an **end-of-step** value: a step that ran six million amps has moved the SOC
        // underneath it, and the question here is where the solve committed, not where
        // the cell ended up. The loop's `v_node` is exactly that — `E_g − i_g·R_g` off
        // the same sources the split uses — so this costs no second solve and no
        // second pass.
        let window_asked = matches!(demand, Demand::Power(_) | Demand::Current(_));

        // The sources the *converged* pass aggregated from — the ones the per-cell
        // split below has to agree with, or the group node voltage and the cell
        // currents would come from different linearizations.
        let solved_src: &[(f64, f64)] = if solve_iterations > 1 {
            &tangent
        } else if implicit || seeded {
            step_src
        } else {
            &cell_src
        };
        // The end-of-step reporting pass recomputes every source from the state it
        // leaves behind, and normally that is the right thing: after a real step a
        // nonlinear cell's `i_last` *is* the current it was just assigned, so the
        // recomputed tangent is taken exactly where the solve put it.
        //
        // A probe step is the exception. `spm::advance` deliberately does not write
        // `i_last` when no time passes, so the recompute would take every tangent
        // where the cell *was* — handing back precisely the stale extrapolation this
        // iteration exists to remove, and making a `dt = 0` voltage read (which is how
        // this repo reads an instantaneous voltage, see the energy-balance property
        // test) blind to the whole slice. So on that one path the pass reports from the
        // converged sources instead. The copy is what lets it, since the pass writes
        // `cell_src` as it goes; it is allocated on no other path, and a linear pack —
        // whose source is the same line at every current — never takes this branch at
        // all.
        //
        // # What else this moves, since "the reported voltage" understates it
        // The substituted `(e, r)` feeds the whole of that loop body, not just `v_g`.
        // Two consequences worth naming rather than leaving to be discovered:
        //
        // * **`soh_resistance`.** The `aging_live` accumulators divide the same
        //   conductance, so an aging SPM pack reports a marginally different resistance
        //   ratio on a probe step than on a real step at the same current. That is
        //   defensible — a porous-electrode cell's `r` is a *differential* resistance
        //   and is operating-point dependent by construction, so there is no
        //   demand-free answer to report — but it does mean the number moves with the
        //   probe's demand. An equivalent-circuit pack, whose `r` is a table lookup,
        //   is unaffected on every path.
        // * **The BMS sees none of it**, and not by luck: this branch requires
        //   `!sensor_tick`, and `bms.sample` below is gated on `sensor_tick`. The
        //   group voltages a probe step assembles are reported and discarded, never
        //   sensed, so no estimator or protection decision is ever taken against a
        //   voltage the next real step would not also produce.
        let report_src: Vec<(f64, f64)> = if nonlinear && !sensor_tick {
            solved_src.to_vec()
        } else {
            Vec::new()
        };
        let report_from_solve = !report_src.is_empty();

        // --- split into per-cell currents, tally heat, and advance each cell.
        // Heat is tallied in every mode (an isothermal pack still reports how much
        // heat it makes); the per-cell array is only materialised when a live
        // thermal network is going to consume it.
        let thermal_live = matches!(self.thermal, ThermalConfig::Network { .. });
        // Cycle-fade bookkeeping reacts to charge *moving*, so like every other
        // physics update it is `dt`-scaled — but the reversal detection that anchors
        // the depth-of-discharge measurement is not, so the whole accumulation takes
        // the explicit zero-length-step gate.
        let aging_accumulates = self.aging.is_some() && dt > 0.0;
        // Plating detection needs no configuration — it is emergent, so the chemistry
        // supplying `[safety]` thresholds is the whole of the opt-in (see
        // [`crate::plating`]). Hoisted out of the loop so a chemistry without the
        // section costs one `Option` check per step rather than one per cell.
        let safety = self.chem.safety.as_ref();
        // Filled below only when `thermal_live`, so on an isothermal pack it stays
        // empty — which is what the integrator's absence expects. Clearing is
        // therefore unconditional and the push is not.
        heat_w.clear();
        // The per-cell current report, borrowed out for this loop and handed back at the
        // end of the step. Written on **every** step including a zero-length one — see
        // [`CellCurrents`] for why this is not a member of the `dt > 0` family — and
        // because the topology cannot change, the resize allocates exactly once in a
        // pack's life.
        let mut i_report = std::mem::take(&mut self.cell_currents).0;
        if i_report.len() != n_cells {
            i_report.clear();
            i_report.resize(n_cells, 0.0);
        }
        let mut q_gen_w = 0.0;
        let mut q_balancing_w = 0.0;
        let mut i_balancing_a = 0.0;
        let mut i_internal_short_a = 0.0;
        let mut i_rejected_a = 0.0;
        // The RC decays each cell's update needs, memoised on `soh_resistance` exactly as
        // the split's are above: once per step on a pack without aging, where every cell
        // used to recompute its own `exp`. See [`crate::ecm::rc_update_decayed`].
        let mut adv_decay_for = f64::NAN;
        let mut adv_decays = [1.0; crate::ecm::MAX_RC_PAIRS];
        for (g, group) in self.groups.iter_mut().enumerate() {
            let (e_gv, r_gv) = group_src[g];
            // The shared node voltage the solve committed to: on a linear pack with
            // `dt > 0` the *end-of-step* one, where the split put every cell of the group
            // (`docs/plans/end-of-step-split.md`); on a probe step or a porous pack, the
            // node the start-of-step or converged sources give. Bleed current and
            // dissipation, and a shorted cell's leakage, are evaluated at this same
            // voltage — the one that produced `i_k` below — so the currents out of the
            // node sum to the currents into it and the pack energy balance closes exactly
            // (see the energy-balance property test).
            let v_node = e_gv - i_g * r_gv;
            let g_bleed = bleed_at(g);
            if g_bleed > 0.0 {
                i_balancing_a += v_node * g_bleed;
                q_balancing_w += v_node * v_node * g_bleed;
                flags |= EventFlags::BALANCING;
            }

            // The operating-point window, on this group's own node voltage. Written as
            // the negation of in-window rather than as `v < lo || v > hi`, because a NaN
            // node voltage answers `false` to both of those and would leave the flag
            // down — the trap the diffusion slice paid for at `soc = 0`.
            // `Demand::check_finite` is a check the *caller* opts into, so `step` can
            // still be handed a NaN.
            if window_asked && !within_inclusive(v_node, self.chem.cell.v_min, self.chem.cell.v_max)
            {
                flags |= EventFlags::OPERATING_POINT_OUT_OF_WINDOW;
            }
            for (k, cell) in group.cells.iter_mut().enumerate() {
                let (e_k, r_k) = solved_src[g * parallel + k];
                // The cell's *internal* branch current, unchanged in form by any
                // shunt: this is what moves charge through the electrodes, so it is
                // what drains SOC, drives the RC pairs, and is charged for throughput.
                // A shorted cell's terminal current is smaller by `v_node · shunt_g`
                // — the part that never leaves the cell.
                let i_k = (e_k - v_node) / r_k;
                // ...and the one number a client could never reconstruct, so it is
                // recorded here rather than re-derived later. This is the *branch*
                // current, not the terminal current: on a shorted cell the two differ by
                // `v_node · shunt_g`, and it is the branch current that moves the
                // carriers a reader is watching.
                i_report[g * parallel + k] = i_k;
                // The converged pass probed this same cell at this same current: same
                // expression, same `solved_src`, same `v_node`. Two things rest on that
                // and neither should rest on an argument alone, so it is checked here on
                // the [`SourceCache`] staleness assert's precedent — every test in the
                // suite becomes a check of it, and release builds pay nothing.
                //
                // * **A probe needs no flag channel.** `dfn::probe_at` returns no
                //   `EventFlags`, and the justification is that the probe the step's
                //   answer rests on is the identical solve `advance` is about to run and
                //   raise `SOLVE_UNCONVERGED` for.
                // * **The deferred optimisation is real.** That identity means a DFN pays
                //   one solve here that the converged probe already did — `advance` could
                //   consume it. Doing so means threading a solved artifact plus its
                //   particle affine maps through `CellModel::advance`, which is a slice of
                //   its own; this assert is what makes the deferral verified rather than
                //   plausible.
                debug_assert!(
                    !nonlinear || i_cell[g * parallel + k].to_bits() == i_k.to_bits(),
                    "cell {g}S{k}P advances at {i_k} A but was probed at {} A",
                    i_cell[g * parallel + k]
                );
                // Heat from the start-of-step state, at the current the solve assigned.
                // The equivalent circuit's heat reads its `R0`, which is the memo's
                // resistance and **not** `r_k` when the pack solved against end-of-step
                // sources — `r_k` then carries the RC pairs' and the charge's share of
                // the step too. The porous-electrode arms read `v_node` and ignore this,
                // and `advance` hands back what corrects their estimate off their own
                // curve. What is *reported* is moved to the end of the step below, once
                // the RC pairs have; what the thermal network integrates is the step mean
                // (for a `Dfn`, the end of the step again: `dfn::advance` says why).
                let mut q = cell.model.heat_w(
                    &self.chem,
                    cell.eff_r0_factor(),
                    cell.eff_capacity_ah(cap_ah),
                    i_k,
                    cell_src[g * parallel + k].1,
                    v_node,
                );
                // An internal short dissipates inside this cell, unlike the balancing
                // bleed (whose resistor is outside every cell and heats nothing). The
                // branch is what keeps a healthy pack's heat bit-for-bit what it was.
                if cell.shunt_g > 0.0 {
                    let i_shunt = v_node * cell.shunt_g;
                    i_internal_short_a += i_shunt;
                    q += v_node * i_shunt;
                }
                let soc_before = cell.model.soc(&self.chem);
                // Read *before* `advance`, because the reversal accumulator below is a
                // difference across it. Model-neutral: the equivalent circuit and the
                // single-particle cell both carry a deficit, so both are billed for going
                // past empty (`docs/plans/porous-reversal.md`), and so does the `Dfn` since
                // v23.
                //
                // Gated on the same flag the consumer is, so that a pack without aging
                // pays for this slice **not at all** rather than "negligibly". That is a
                // claim about the diff, which is checkable, instead of a claim about a
                // benchmark on a box `docs/plans/pack-step-perf.md` records as bimodal.
                let deficit_before = if aging_accumulates {
                    cell.model.soc_deficit()
                } else {
                    0.0
                };
                let temp_before = cell.model.temp_k();
                let eff_cap = cap_ah * cell.capacity_factor;
                let soh_cap = cell.aging.capacity_multiplier();
                let eff_r0 = cell.eff_r0_factor();
                // Plating: cold, charging, and above the C-rate threshold, judged from
                // the same start-of-step state that produced `i_k`. This is an
                // *observation*, so unlike every accumulator it is deliberately not
                // gated on `dt > 0` — a zero-length probe step reports the conditions
                // it finds, exactly as it already reports `q_gen_w` and `BALANCING`.
                // Nothing here mutates, so that stays free.
                // On a cell running the plating reaction the threshold is not evaluated at all:
                // its flag comes out of the cell's own advance (lithium plated on this step),
                // and its cost out of the electrodes (`docs/plans/phase-12-slice-c-health.md`).
                let reaction = cell.model.runs_plating();
                let plating = !reaction
                    && safety.is_some_and(|s| plating_risk(s, i_k, temp_before, eff_cap * soh_cap));
                if plating {
                    flags |= EventFlags::PLATING_RISK;
                }
                // The dead store before the advance, for the dendrite short's amp-hours: a
                // difference across it, read only where it is consumed, as the deficit is.
                let dead_before = if aging_accumulates && reaction {
                    cell.model
                        .plated_lithium_mol(&self.chem)
                        .map_or(0.0, |(_, d)| d)
                } else {
                    0.0
                };
                // The same multiplier the split above used, from the same start-of-step
                // state: `advance` has not run yet.
                let soh_r = cell
                    .model
                    .rc_resistance_multiplier(&self.chem, cell.aging.resistance_multiplier());
                if soh_r.to_bits() != adv_decay_for.to_bits() {
                    adv_decays = rc_decays(&self.chem, soh_r, dt);
                    adv_decay_for = soh_r;
                }
                let advanced = cell.model.advance(
                    &self.chem,
                    i_k,
                    dt,
                    eff_r0,
                    eff_cap,
                    soh_cap,
                    soh_r,
                    v_node,
                    &adv_decays,
                );
                flags |= advanced.flags;
                // --- charge the clamp refused, and the heat that refusing it makes.
                //
                // This is the one term that cannot be evaluated from start-of-step
                // state: whether a step clamps, and by how much, is only known once
                // the coulomb count has run. That is why the heat tally below sits
                // *after* `advance` rather than with the rest of the reporting, and
                // the ordering is load-bearing rather than stylistic.
                //
                // Only the upper clamp reaches this at all. The lower one used to, and
                // no longer does: a cell driven past empty now carries the charge as a
                // deficit and pays for it with a falling open-circuit voltage, so there
                // is nothing left there to reject and `rejected_as` comes back `0.0`.
                // The sign test below is therefore about a case that cannot occur rather
                // than a case that is skipped — kept, because "the only value that
                // reaches here is negative" is a claim about another function, and the
                // guard costs nothing.
                //
                // Booking the reversal work as *heat* was the rival, and it is refused
                // on purpose: that term grows without bound as the cell is drained
                // further, feeds the thermal network, and would put `t_onset_k` within
                // reach of every drive-flat scenario in the repo — emergent physics'
                // clothes on a modelling artifact. See `docs/plans/low-clamp-reversal.md`
                // and, for the charge side this mirrors, `docs/plans/energy-hole.md`.
                if advanced.rejected_as != 0.0 && dt > 0.0 {
                    i_rejected_a += advanced.rejected_as / dt;
                    if advanced.rejected_as < 0.0 {
                        // `OCV(1.0)` — the endpoint the charge was being pushed
                        // against, not the SOC the step started from. On LFP the last
                        // 2 % of that table climbs 180 mV, so the difference is real.
                        // On a chemistry with `[charge_acceptance]` the cell is still
                        // below full while it refuses, and the same call reads its own
                        // end-of-step `OCV(soc)` — the electrode the oxygen is evolving
                        // at, which is where that energy is dissipated.
                        //
                        // Read from the **cell**, not hoisted out of the chemistry, since
                        // v18: the endpoint a refused charge is pushed against is now a
                        // per-cell quantity on a chemistry that declares `[hysteresis]`
                        // or an `ocv.t_ref_k`, because both displace the source and a
                        // full cell being pushed harder is displaced the most. Hoisting a
                        // bare table lookup here would leave that energy out of the
                        // thermal ledger on exactly the chemistry the term was built for.
                        //
                        // It is bit-identical for every chemistry that has neither: the
                        // clamp puts `soc` at exactly `1.0` with a zero deficit, which is
                        // `open_circuit_v`'s early return, so both new terms take their
                        // `None` path and the expression is the table lookup it was. The
                        // cost moves rather than growing — a pack that never clamps no
                        // longer pays a lookup per step, and one that does pays a lookup
                        // per *rejecting cell* instead of amortising one across the pack.
                        q -= cell.model.rejection_ocv_v(&self.chem) * advanced.rejected_as / dt;
                    }
                }
                // A porous cell's electrolyte oxidation past full (Phase 13): charge passed
                // and stored nowhere, so it is the circuit's meaning of a rejection — but its
                // heat is already in the cell's own terms, so it is counted and not booked.
                if advanced.oxidised_as != 0.0 && dt > 0.0 {
                    i_rejected_a += advanced.oxidised_as / dt;
                }
                // Tallied here, below `advance`, for the reason above. The mutation is
                // guarded on a non-zero rejection rather than written unconditionally:
                // `q + 0.0` is bit-identical to `q` for every value except `-0.0`,
                // which would become `+0.0` and move a trajectory for no physics.
                // --- the heat this step *reports*: at the end-of-step overpotential,
                // which is where the solve put every parallel cell on one shared node and
                // therefore the only instant at which `v_terminal · i_actual` plus this
                // closes the energy ledger. See `docs/plans/end-of-step-split.md`.
                // `rc_delta_v` is exactly `0.0` for a zero-length step, and the guard
                // keeps it bit-identical — the rejection tally's `-0.0` argument again.
                let delta = advanced.rc_delta_v;
                // A porous cell driven past its edge adds the reversal channel's own share,
                // which `i·(U_eq − V)` cannot express: the particles may be paying the
                // deficit back at zero terminal current. Exactly `0.0` everywhere else, and
                // guarded for the same `-0.0` reason.
                let rev = advanced.reversal_w;
                let q_end = if delta == 0.0 { q } else { q + i_k * delta };
                q_gen_w += if rev == 0.0 { q_end } else { q_end + rev };
                if thermal_live {
                    // --- and the one number that is *not* `q`: the heat this step
                    // really generated, rather than the heat its first instant was
                    // generating.
                    //
                    // `q` above is evaluated from start-of-step state, and what is
                    // reported is the step's last instant. Neither is what the step
                    // generated: the RC overpotentials move across it — that is the
                    // whole reason they exist — so the heat does too. The correction is
                    // the current times the amount by which the step *mean* of the
                    // overpotential exceeds its start-of-step value, and it is exact for
                    // the piecewise-constant current this model already assumes: see
                    // [`crate::ecm::rc_step_mean_excess_v`] and
                    // `docs/plans/step-mean-heat.md`.
                    //
                    // Only the network sees the mean. `q_gen_w` reports the end-of-step
                    // instant because that is the partner of the end-of-step terminal
                    // voltage in the four-term balance
                    // `properties.rs::electrical_and_heat_energy_balance` closes to
                    // rounding — the one instant at which a single node voltage speaks
                    // for every cell of a group (`docs/plans/end-of-step-split.md`).
                    //
                    // The guard is not an optimisation. `rc_mean_excess_v` is exactly
                    // `0.0` for a zero-length step, and `q + i·0.0` is `q` for every value but `-0.0` — which would
                    // become `+0.0` and move a trajectory for no physics, the same trap
                    // the rejection tally above is written around.
                    let excess = advanced.rc_mean_excess_v;
                    let rev = advanced.reversal_mean_w;
                    let q_mean = if excess == 0.0 { q } else { q + i_k * excess };
                    // A porous cell's exact reversible mean (Phase 11): `0.0` on every cell
                    // whose chemistry has no entropy coefficient, guarded as above.
                    let entropic = advanced.entropic_mean_w;
                    let q_mean = if entropic == 0.0 {
                        q_mean
                    } else {
                        q_mean + entropic
                    };
                    // Series-major, parallel-minor — the index order `thermal`
                    // expects.
                    heat_w.push(if rev == 0.0 { q_mean } else { q_mean + rev });
                }
                if aging_accumulates {
                    // --- charge delivered past empty, which is the third quantity this
                    // step has to hand the aging layer and the only one that is a
                    // *difference* rather than a reading.
                    //
                    // `eff_cap · soh_cap` is exactly the product `coulomb_step` divided
                    // by on this step, and using anything else — a post-tick state of
                    // health, or `cap_ah` without its factors — produces amp-hours that
                    // do not correspond to charge that crossed the terminals. That is a
                    // silent leak rather than a visible one, so it is pinned by
                    // `reversal_damage.rs::reversal_ah_matches_current_integral` instead
                    // of by this comment.
                    //
                    // `max(0, ·)` is what makes repayment free: charging a reversed cell
                    // shrinks the deficit, and the damage was done on the way down.
                    let ah_reversed =
                        (cell.model.soc_deficit() - deficit_before).max(0.0) * eff_cap * soh_cap;
                    // Throughput from the cell's own current, half-cycle direction
                    // from the pack's — see `CellAging::accumulate` for why the two
                    // differ, and what goes wrong if they do not.
                    cell.aging
                        .accumulate(i_k, i_g, dt, soc_before, plating, ah_reversed);
                    // Lithium a full `Spm` negative deposited as metal (Phase 13), billed at the
                    // threshold's own per-amp-hour keys — unless the threshold already billed
                    // this step's whole charge, of which the deposit is a part.
                    if advanced.deposited_as < 0.0 && !plating {
                        cell.aging
                            .accumulate_dead_ah(-advanced.deposited_as / 3600.0);
                    }
                    // The lithium that died as metal on this step, in amp-hours: what a
                    // reaction cell's dendrite short rolls against. `max(0, ·)` only guards a
                    // store that cannot shrink.
                    if reaction {
                        let dead = cell
                            .model
                            .plated_lithium_mol(&self.chem)
                            .map_or(0.0, |(_, d)| d);
                        cell.aging.accumulate_dead_ah(
                            (dead - dead_before).max(0.0) * spm::FARADAY_C_PER_MOL / 3600.0,
                        );
                    }
                }
            }
        }

        // --- integrate temperatures against that heat.
        //
        // Exothermic self-heating rides this integrator rather than the per-cell heat
        // tally above, because unlike every other heat term it is a function of the
        // temperature being solved for: held constant across the step it would be
        // meaningless, and the whole phenomenon is the feedback. That is also why
        // runaway is gated on a live network — an `Isothermal` pack has no temperature
        // dynamics for the reaction to act on, so it never reacts. Venting is the
        // exception and is judged in the reporting pass below, because "this cell got
        // that hot" is an observation that means the same thing in either mode.
        let mut q_runaway_w = 0.0;
        if let ThermalConfig::Network { k_neighbor_w_per_k } = self.thermal {
            let t_env = env.t_coolant.unwrap_or(env.t_ambient);
            let onset_k = safety.map_or(f64::INFINITY, |s| s.t_onset_k);
            temps.clear();
            // One comparison per cell is the whole cost of runaway on a pack that is
            // not on fire: below onset nothing can react, so the per-cell exothermic
            // state is not even gathered and the integrator takes its original path.
            let mut any_at_onset = false;
            for group in &self.groups {
                for cell in &group.cells {
                    let t = cell.model.temp_k();
                    any_at_onset |= t >= onset_k;
                    temps.push(t);
                }
            }
            // …and one more comparison decides whether this step is long enough that a
            // cell could cross onset inside it. Above that gate the state is gathered
            // even on a pack that is nowhere near hot, because the ignition watch in
            // `thermal` reads it to know when to stop a stretch. It is a `dt` no
            // real-time client takes, and one that is already paying for hundreds of
            // banded solves, so the ordinary path gathers and allocates exactly what it
            // did before.
            let watching = safety.is_some()
                && crate::thermal::resolves_ignition_within_step(
                    &self.chem.thermal,
                    k_neighbor_w_per_k,
                    dt,
                );
            let mut runaway: Vec<CellRunaway> = if any_at_onset || watching {
                let mut v = Vec::with_capacity(n_cells);
                for group in &self.groups {
                    for cell in &group.cells {
                        v.push(cell.runaway);
                    }
                }
                v
            } else {
                Vec::new()
            };
            // `euler_substep` clears and refills this before touching it, on every
            // sub-step, so it carries nothing at all — not even within one step.
            let report = advance_temperatures(
                temps,
                thermal_scratch,
                heat_w,
                &mut runaway,
                &ThermalStep {
                    series,
                    parallel,
                    params: &self.chem.thermal,
                    k_neighbor_w_per_k,
                    t_env,
                    dt,
                    safety,
                },
            );
            if report.reacting {
                flags |= EventFlags::THERMAL_RUNAWAY;
                // Mean reaction power over the step. At `dt == 0` no time passed for
                // anything to be released, so report the instantaneous rate the same
                // `reaction_power` would give — one definition, evaluated at the same
                // start-of-step temperatures the gate used, and the limit of the mean
                // as `dt` shrinks.
                q_runaway_w = if dt > 0.0 {
                    report.released_j / dt
                } else {
                    let s = safety.expect("`reacting` implies safety is Some");
                    temps
                        .iter()
                        .zip(runaway.iter())
                        .map(|(&t, r)| reaction_power(s, t, r.energy_remaining_j))
                        .sum()
                };
            }
            let mut i = 0;
            let write_runaway = runaway.len() == n_cells;
            for group in &mut self.groups {
                for cell in &mut group.cells {
                    cell.model.set_temp_k(temps[i]);
                    if write_runaway {
                        cell.runaway = runaway[i];
                    }
                    i += 1;
                }
            }
        }
        self.sim_time_s += dt;

        // --- aging, on its own coarse sub-clock. Deliberately sequenced *here*:
        // after the temperatures and SOCs it reads have settled, and before the
        // reporting pass below — which recomputes every cell's Thévenin source and
        // memoises it. Running aging after that pass would leave the memo describing
        // pre-aging resistances, poisoning the next step with no invalidation point
        // to catch it. Running it here costs nothing and needs no invalidation at all.
        let film = self
            .aging
            .as_ref()
            .is_some_and(|a| a.calendar() == CalendarModel::Film);
        // The film's report covers this step, so every step that advances time starts it
        // at zero, tick or no tick. No allocation after the first step: `clear` keeps the
        // capacity `resize` then refills.
        if film && aging_accumulates {
            self.film_energy.0.clear();
            self.film_energy.0.resize(n_cells, 0.0);
        }
        if aging_accumulates {
            // Both `expect`s are structural, not hopeful: `aging_accumulates` implies
            // `self.aging.is_some()`, and `Pack::new` rejects that configuration
            // unless the chemistry supplies coefficients.
            let elapsed = self
                .aging
                .as_mut()
                .expect("aging_accumulates implies aging is configured")
                .advance(dt);
            if let Some(dt_age) = elapsed {
                // Assembled once per tick rather than once per cell. `reversal` is not an
                // `Option`: `[reversal]` is required of every chemistry, so unlike the
                // plating coefficients it is always available and the "costs nothing" case
                // is a zero coefficient rather than a missing section. See
                // `docs/plans/reversal-damage.md`.
                let fade =
                    FadeParams {
                        aging: self.chem.aging.as_ref().expect(
                            "Pack::new rejects aging config without chemistry coefficients",
                        ),
                        safety: self.chem.safety.as_ref(),
                        reversal: &self.chem.reversal,
                        film,
                        dead_hazard_per_ah: self
                            .chem
                            .dfn
                            .as_ref()
                            .and_then(|d| d.plating.as_ref())
                            .map_or(0.0, |pl| pl.short_hazard_per_dead_ah),
                    };
                // Borrow the two mutable fields once, up front: `groups` and `rng` are
                // disjoint, and naming them here keeps the plating roll below from
                // looking like a second mutable borrow of `self`.
                let rng = &mut self.rng;
                let film_energy = &mut self.film_energy.0;
                let mut cell_idx = 0;
                // Series-major, parallel-minor — the same order the scatter draws use,
                // and the order the plating short roll's determinism depends on. Any
                // reordering here silently changes which cell gets which draw and
                // therefore the whole trajectory; see `CellAging::tick`.
                for group in &mut self.groups {
                    for cell in &mut group.cells {
                        let (temp_k, soc) = (cell.model.temp_k(), cell.model.soc(&self.chem));
                        // `Some` exactly on a cell running the reaction (a `Dfn` with a store), the
                        // same test the step's accumulation used, so the two cannot disagree.
                        let dead = cell.model.dead_capacity_fraction(&self.chem);
                        let shorted = cell.aging.tick(&fade, dt_age, temp_k, soc, dead, rng);
                        // The film grows on the same tick, at this cell's own potential and
                        // temperature, after the bookkeeping above read the state it was
                        // stressed at. Its lithium leaves the particle here; the reporting
                        // pass below recomputes every source from the state it leaves.
                        if film {
                            film_energy[cell_idx] = cell.model.grow_film(
                                &self.chem,
                                cell.eff_r0_factor(),
                                cell.eff_capacity_ah(cap_ah),
                                dt_age,
                            );
                        }
                        cell_idx += 1;
                        if shorted {
                            // A plating short is physically the same object an injected
                            // `SoftInternalShort` creates, so it lands the same way:
                            // conductances add, and the shunt is *not* an input to the
                            // memoised Thévenin source, so this needs no cache
                            // invalidation (see [`crate::faults`]). It takes effect from
                            // the next step's solve, because this step's currents were
                            // already computed — which is the same one-step latency
                            // every other end-of-step state change has.
                            //
                            // `plating_short_ohms > 0` is guaranteed here, but only by
                            // a chain across three files: `validate()` requires it
                            // whenever the hazard is positive, `short_probability`
                            // returns zero unless the hazard is positive, and `tick`
                            // only rolls on a positive probability. The assert makes
                            // that chain mechanically checked instead of narratively
                            // true — the same reason the Thévenin memo carries one.
                            if let Some(s) = safety {
                                debug_assert!(
                                    s.plating_short_ohms > 0.0,
                                    "a plating short rolled against a non-positive \
                                     resistance: validation should have rejected this \
                                     chemistry"
                                );
                                cell.shunt_g += 1.0 / s.plating_short_ohms;
                            }
                        }
                    }
                }
            }
        }

        // --- end-of-step reporting. Recompute each group's shared node voltage
        // from end-of-step state with the same pack current, so parallel cells
        // report one consistent terminal voltage (v_cell is per group).
        let mut v_terminal = 0.0;
        let mut v_cell_min = f64::INFINITY;
        let mut v_cell_max = f64::NEG_INFINITY;
        let mut t_min = f64::INFINITY;
        let mut t_max = f64::NEG_INFINITY;
        let mut rem_ah = 0.0; // Σ soc_k · eff_cap_k  (eff_cap folds in SOH)
        let mut nom_ah = 0.0; // Σ eff_cap_k
                              // Pack SOH aggregates. Both are gated on aging being live, so a pack
                              // that cannot age pays nothing for them and reports exactly 1.0.
                              //
                              // Capacity: Σ(cap·factor·soh) / Σ(cap·factor) — capacity-weighted, the
                              // same shape `soc_true` already uses, and it reads as "fraction of
                              // nominal pack capacity still there".
                              //
                              // Resistance: r_pack / r_pack_nominal, the ratio of what the pack's cells
                              // actually present to what unworn cells would. Accumulated from the same
                              // conductances the voltage solve needs, but **excluding the bleed
                              // conductance** — a closed balancing switch lowers the group's impedance
                              // without any cell having got better, and it would otherwise wander into
                              // a number that is supposed to be about health.
        let aging_live = self.aging.is_some();
        let mut cap_nominal_ah = 0.0; // Σ cap·factor, SOH excluded
        let mut rep_ah = 0.0; // Σ cap·factor·soh_reported
        let mut r_pack_cells = 0.0; // Σ_g 1/Σ_k G_k
        let mut r_pack_nominal = 0.0; // Σ_g 1/Σ_k soh_k·G_k
                                      // Group voltages are gathered only when something will sense them.
                                      // Gathered below only when something will sense it, so like `heat_w` the
                                      // clear is unconditional and the push is not: empty means "nothing sensed
                                      // this pack", which is a reading a stale buffer would falsify.
        v_group.clear();
        // Venting is judged here, from end-of-step temperatures, so it also covers an
        // `Isothermal` pack (which never enters the integrator that latches it
        // in-flight) and a cell built above the threshold. The per-cell bit is the
        // state; the flag below is re-derived from it every step rather than being
        // remembered, which is what keeps `EventFlags`'s "not sticky" contract honest —
        // `VENTED` means "this pack contains a vented cell", exactly as
        // `CONTACTOR_OPEN` means "this pack's contactor is open".
        let mut any_vented = false;
        for (g_idx, group) in self.groups.iter_mut().enumerate() {
            let mut sum_g = bleed_at(g_idx);
            let mut sum_eg = 0.0;
            let mut sum_g_cells = 0.0;
            let mut sum_g_nominal = 0.0;
            for (k, cell) in group.cells.iter_mut().enumerate() {
                let hot = safety.is_some_and(|s| is_vented(s, cell.model.temp_k()));
                // Read for reporting always; *write* only when time passed. A probe step
                // is an observation, and latching an irreversible bit on one would let
                // the act of looking at a hot pack change its state — the fourth member
                // of the `dt > 0` family after the BMS sensor clock, the aging sub-clock
                // and the fault queue. `PLATING_RISK` needs no such gate only because
                // detecting it mutates nothing; this does.
                if hot && sensor_tick {
                    cell.runaway.vented = true;
                }
                any_vented |= cell.runaway.vented || hot;
                let (e, r) = cell.model.source_hinted(
                    &self.chem,
                    cell.eff_r0_factor(),
                    cell.eff_capacity_ah(cap_ah),
                    &mut hints[g_idx * parallel + k],
                );
                // This is the *next* step's start-of-step source: nothing below
                // mutates a cell, so the state it was computed from is the state the
                // next step will find. Memoise it (see [`SourceCache`]) — the memo
                // always holds this value, never the reported one below.
                cell_src[g_idx * parallel + k] = (e, r);
                // See `report_src`: identical to `(e, r)` on every path but a probe
                // step over a nonlinear pack.
                let (e, r) = if report_from_solve {
                    report_src[g_idx * parallel + k]
                } else {
                    (e, r)
                };
                let g = 1.0 / r;
                // Same membership as the start-of-step aggregation above: the shunt is
                // part of the node's conductance, so the reported group voltage is the
                // one the next step will solve at. `sum_g_cells` below deliberately
                // excludes it — a shorted cell is not a healthier cell.
                sum_g += g + cell.shunt_g;
                sum_eg += e * g;
                t_min = t_min.min(cell.model.temp_k());
                t_max = t_max.max(cell.model.temp_k());
                let cap_nominal = cap_ah * cell.capacity_factor;
                // The capacity the model was told — what its `soc` is a fraction of, so
                // what `soc_true` must weight by.
                let eff_cap = cap_nominal * cell.soh_capacity_reported(&self.chem);
                rem_ah += cell.model.soc(&self.chem) * eff_cap;
                nom_ah += eff_cap;
                if aging_live {
                    cap_nominal_ah += cap_nominal;
                    // The capacity the cell reports having. The same product as
                    // `eff_cap` today, summed in the same order, so the ratio it feeds
                    // did not move when the two were split; see `Cell::soh_capacity_reported`.
                    rep_ah += cap_nominal * cell.soh_capacity_reported(&self.chem);
                    sum_g_cells += g;
                    // 1/r_nominal = multiplier/r, since r already carries it. This divides
                    // out exactly what the model was handed, which is why it reads the
                    // *applied* multiplier: a resistance added outside it (Phase 10's film,
                    // in series) is not divided out, so the model must supply the unworn
                    // conductance itself before the reported ratio can include one.
                    sum_g_nominal += match cell.model.film_resistance_ohm(&self.chem) {
                        Some(r_film) => cell.aging.resistance_multiplier() / (r - r_film),
                        None => cell.aging.resistance_multiplier() * g,
                    };
                }
            }
            if aging_live {
                r_pack_cells += 1.0 / sum_g_cells;
                r_pack_nominal += 1.0 / sum_g_nominal;
            }
            let v_g = (sum_eg - i_g) / sum_g; // = E_g' − I_g·R_g'
            v_terminal += v_g;
            v_cell_min = v_cell_min.min(v_g);
            v_cell_max = v_cell_max.max(v_g);
            if self.bms.is_some() {
                v_group.push(v_g);
            }
        }

        // --- sample the sensors from the end-of-step state, for the *next* step to
        // act on. This is the only place ground truth crosses into the BMS, and it
        // crosses through the sensor error model.
        if sensor_tick {
            if let Some(bms) = &self.bms {
                // Read the probes through a shared borrow: `groups` and `bms` are
                // distinct fields, so this needs no copy of the probe list.
                temp_probe_k.clear();
                temp_probe_k.extend(bms.config().temp_probes.iter().map(|&(s, p)| {
                    // Validated in range at construction; the fallback keeps
                    // `step` panic-free should that ever stop holding.
                    self.groups
                        .get(s as usize)
                        .and_then(|g| g.cells.get(p as usize))
                        .map_or(f64::NAN, |c| c.model.temp_k())
                }));
                let sim_time_s = self.sim_time_s;
                let bms = self.bms.as_mut().expect("matched as Some just above");
                bms.sample(v_group, temp_probe_k, i_g, sim_time_s, &mut self.rng);
                // Injected sensor faults are the last word — applied after the
                // sensor's own offset and noise, and after the noise draw has already
                // happened, so a stuck sensor reads exactly its stuck value without
                // shifting the RNG stream (see [`crate::faults`]).
                bms.corrupt_sensors(self.faults.sensor_faults());
                // The balancer re-decides here, on the frame as corrupted, and not in
                // the solve that reads the result — see `Bms::bleed_conductances`.
                bms.update_bleed_latches();
            }
        }
        if any_vented {
            flags |= EventFlags::VENTED;
        }
        let soc_bms = self.bms.as_ref().map(Bms::soc_estimate);
        // Hand the buffer back, now holding the next step's start-of-step sources.
        self.src_cache = SourceCache(cell_src);
        self.ocv_hints = OcvHints(hints);
        // Likewise, now holding what each cell just carried — or, on a probe step, what
        // it carried over the last step that moved.
        self.cell_currents = CellCurrents(i_report);

        Telemetry {
            v_terminal,
            i_actual: i_g,
            soc_true: rem_ah / nom_ah,
            soc_bms,
            t_min,
            t_max,
            v_cell_min,
            v_cell_max,
            // Without aging these are exactly 1.0 by construction, not by rounding:
            // every cell's SOH is the literal 1.0 the pack was built with.
            soh_capacity: if aging_live {
                rep_ah / cap_nominal_ah
            } else {
                1.0
            },
            soh_resistance: if aging_live {
                r_pack_cells / r_pack_nominal
            } else {
                1.0
            },
            q_gen_w,
            q_runaway_w,
            q_balancing_w,
            i_balancing_a,
            i_internal_short_a,
            i_external_short_a,
            i_rejected_a,
            solve_iterations,
            flags,
        }
    }

    /// Clear a latched BMS hard fault, closing the contactor. Returns `true` if a
    /// fault was actually cleared.
    ///
    /// This is the operator-reset seam. A hard fault (a measurement past a chemistry
    /// limit *plus* its configured margin) latches the contactor open precisely so
    /// that it does not silently re-close when the condition passes; getting the pack
    /// back requires an explicit decision from outside the engine.
    pub fn clear_bms_fault(&mut self) -> bool {
        self.bms.as_mut().is_some_and(Bms::clear_fault)
    }

    /// The pack's BMS, or `None` if it has none.
    ///
    /// Gives a client (or a test) the BMS's *beliefs* — its SOC estimate and the last
    /// sensor frame — for side-by-side comparison against the ground truth in
    /// [`Telemetry`] and [`Pack::cell`]. That comparison is the point.
    #[must_use]
    pub fn bms(&self) -> Option<&Bms> {
        self.bms.as_ref()
    }
}

/// Is `v` inside `[lo, hi]`, both ends included?
///
/// # Why this is a named function and not the expression
/// Its callers want the *negation* — "did this leave the window" — and the two spellings
/// are not equivalent for a NaN. `!(v >= lo && v <= hi)` answers `true` for a NaN, which
/// is the honest answer; the form clippy's `nonminimal_bool` rewrites it into,
/// `v < lo || v > hi`, answers `false` and lets a NaN operating point pass for an
/// in-window one. The engine has already paid for that confusion once, at `soc = 0`,
/// where `x >= 1.0` answering `false` for a NaN let the value reach a Thévenin source and
/// spread across a whole parallel group with no flag and no failing test (see
/// [`crate::ecm`]'s diffusion guard, and `docs/plans/diffusion-overpotential.md`).
///
/// Wrapping the positive form in a name keeps the NaN-honest behaviour and keeps clippy
/// quiet, which is the same device `chem.rs` uses for its own version of this.
#[must_use]
/// The root of a **decreasing** scalar function, by Newton safeguarded with a bracket.
///
/// `f(x)` returns `(f, s)` with `s = −df/dx > 0`. Newton's step `x + f/s` is taken while it
/// stays inside the bracket the signs seen so far define; outside it, or not finite, the
/// bracket is bisected. `(lo, hi)` is a bracket the caller already knows (infinite ends if
/// not). Until both ends are known each step is at most `step` and at least twice the last,
/// so a nearly flat stretch — where Newton's step is tiny however far the root — is crossed
/// geometrically rather than at a constant crawl. Returns the last `x` once `|f| <= tol`,
/// `None` if `f` stops being finite or the search runs out.
fn solve_decreasing(
    mut x: f64,
    mut step: f64,
    (mut lo, mut hi): (f64, f64),
    tol: f64,
    mut f: impl FnMut(f64) -> (f64, f64),
) -> Option<f64> {
    // `lo` has `f > 0` (the root lies above it), `hi` has `f < 0`.
    let mut last = 0.0_f64;
    for _ in 0..SETTLE_ITER_CAP {
        let (fx, sx) = f(x);
        if !fx.is_finite() {
            return None;
        }
        if fx.abs() <= tol {
            return Some(x);
        }
        if fx > 0.0 {
            lo = lo.max(x);
        } else {
            hi = hi.min(x);
        }
        let newton = x + fx / sx;
        let next = if lo.is_finite() && hi.is_finite() {
            if newton.is_finite() && newton > lo && newton < hi {
                newton
            } else {
                0.5 * (lo + hi)
            }
        } else {
            let toward = if newton.is_finite() {
                (newton - x).clamp(-step, step)
            } else {
                step.copysign(fx)
            };
            // At least double the last step while the sign has not changed.
            let grown = if last != 0.0 && toward.signum() == last.signum() {
                toward.abs().max(2.0 * last.abs()).copysign(toward)
            } else {
                toward
            };
            last = grown;
            step = step.max(2.0 * grown.abs());
            x + grown
        };
        if next == x {
            // The bracket has closed to adjacent floats: as near as `f64` gets.
            return Some(x);
        }
        x = next;
    }
    None
}

/// Iteration cap for each of [`settle_group`]'s two searches. Bisection alone halves a
/// bracket per iteration, so this is room to close any finite bracket to `f64` resolution.
const SETTLE_ITER_CAP: u32 = 200;

/// One parallel group's split under a group current `i_g` \[A\], settled by search rather
/// than by the pass loop's tangents: the node voltage `V` at which the cells' currents,
/// less the leakage `g_leak·V` (bleed and internal shorts), sum to `i_g`, each cell's
/// current being the one at which its own end-of-step curve reads `V`.
///
/// Both searches are [`solve_decreasing`]: a cell's terminal voltage falls as its current
/// rises, so its current at `V` falls as `V` rises, and so does the group's sum. `seed(k)`
/// starts cell `k`'s search, and the node's is bracketed by the curves themselves (below).
/// On success `lines` holds each cell's tangent at its settled current, re-anchored to pass
/// through `(i, V)`; on failure `lines` is scratch and the caller discards it.
#[allow(clippy::too_many_arguments)]
fn settle_group(
    cells: &[Cell],
    chem: &ChemistryParams,
    cap_ah: f64,
    dt: f64,
    i_g: f64,
    g_leak: f64,
    seed: impl Fn(usize) -> f64,
    lines: &mut [(f64, f64)],
) -> bool {
    let probe = |cell: &Cell, i: f64| {
        cell.model.probe_at(
            chem,
            cell.eff_r0_factor(),
            cell.eff_capacity_ah(cap_ah),
            i,
            dt,
            false,
        )
    };
    // The current a cell carries at node voltage `v`, from `seed`.
    let current_at = |cell: &Cell, v: f64, seed: f64| {
        let step = cell.eff_capacity_ah(cap_ah).max(seed.abs());
        solve_decreasing(
            seed,
            step,
            (f64::NEG_INFINITY, f64::INFINITY),
            0.1 * SOLVE_TOL_V,
            |i| {
                let (vk, (_, r)) = probe(cell, i);
                (vk - v, r)
            },
        )
    };
    let n = cells.len();
    let mut seeds = [0.0_f64; MAX_PARALLEL_SETTLE];
    if n > MAX_PARALLEL_SETTLE {
        return false;
    }
    for (k, x) in seeds[..n].iter_mut().enumerate() {
        *x = seed(k);
    }
    // The node is bracketed by the cells' own curves at an even share: the currents sum to
    // the group's, so some cell carries at least the share and some at most, and each
    // curve falls with its current — so the node is no higher than the highest of the
    // curves there and no lower than the lowest. (Leakage moves the share a little; the
    // bracket is widened by one step if it misses, which the search then checks.)
    let share = i_g / n as f64;
    let (mut v_lo, mut v_hi) = (f64::INFINITY, f64::NEG_INFINITY);
    for cell in cells {
        let v = probe(cell, share).0;
        v_lo = v_lo.min(v);
        v_hi = v_hi.max(v);
    }
    if !(v_lo.is_finite() && v_hi.is_finite()) {
        return false;
    }
    let v0 = 0.5 * (v_lo + v_hi);
    let mut failed = false;
    let pad = if g_leak > 0.0 {
        0.5 * (v_hi - v_lo) + SOLVE_TOL_V
    } else {
        0.0
    };
    let v = solve_decreasing(v0, 0.5, (v_lo - pad, v_hi + pad), f64::MIN_POSITIVE, |v| {
        let mut sum_i = -g_leak * v - i_g;
        let mut sum_g = g_leak;
        for (k, cell) in cells.iter().enumerate() {
            match current_at(cell, v, seeds[k]) {
                Some(i) => {
                    seeds[k] = i;
                    sum_i += i;
                    sum_g += 1.0 / probe(cell, i).1 .1;
                }
                None => {
                    failed = true;
                    return (f64::NAN, 1.0);
                }
            }
        }
        // In volts, the loop's own residual: how far the node is from where these
        // currents would put it.
        let gap = sum_i / sum_g;
        (if gap.abs() <= SOLVE_TOL_V { 0.0 } else { sum_i }, sum_g)
    });
    let Some(v) = v else {
        return false;
    };
    if failed {
        return false;
    }
    for (k, cell) in cells.iter().enumerate() {
        let i = seeds[k];
        let (_, (_, r)) = probe(cell, i);
        lines[k] = (v + i * r, r);
    }
    true
}

/// The widest parallel group [`settle_group`] settles: its per-cell seeds live on the stack,
/// which keeps the fallback, like the rest of `Pack::step`, free of allocation.
const MAX_PARALLEL_SETTLE: usize = 64;

fn within_inclusive(v: f64, lo: f64, hi: f64) -> bool {
    v >= lo && v <= hi
}

/// The range of **pack** current \[A, discharge-positive\] over which every cell, split
/// on `lines` through the node voltages `group_src` gives, stays inside the range of
/// current its own model can carry over a step of `dt` seconds
/// ([`crate::CellModel::current_window`]), widened to contain zero; `None` where that range
/// is empty or not finite, and where no cell declares a range at all.
///
/// # Closed form
/// A cell's current is affine in the pack current, with a positive slope: the group
/// node is `V = E_g − I·R_g`, so `i_k = (E_k − E_g)/R_k + I·R_g/R_k`. Each cell's range
/// therefore maps to one interval of `I`, and the pack's is their intersection — the
/// same current runs through every series group.
///
/// # Why zero has to be inside it
/// The pack holds a demand's current to this range *before* protection, and damps its
/// trial currents into it. Protection only ever moves a current towards zero, and the
/// damping argument that it cannot un-refuse a refused current rests on every trial
/// lying between currents protection passed. Both survive the hold exactly when zero is
/// in the range.
///
/// So the range is widened to take zero in. That is also what a cell at an edge needs: one
/// that a step ended exactly at empty sits a rounding hair past it or not, and its own range
/// then runs from a charge up to about `±1e-16` A; one a current demand drove further past
/// empty has a range that stops short of zero. Either may rest — resting is what the pack
/// would do with no demand at all — but not be moved further out. Measured without the
/// widening, a scattered 1S1P at an unmeetable 10 W sat at empty for an hour and was then
/// pushed a further 0.5 mA past it, with `SOC_CLAMPED_LOW`. The same widening admits the
/// one other way zero can fall outside: a group circulating so hard on these lines that at
/// zero pack current a cell is outside its range. An **empty** intersection — no pack
/// current keeps every cell inside — is not used; the probes are still held.
#[must_use]
fn pack_current_window(
    groups: &[ParallelGroup],
    chem: &ChemistryParams,
    lines: &[(f64, f64)],
    group_src: &[(f64, f64)],
    cap_ah: f64,
    dt: f64,
) -> Option<(f64, f64)> {
    let mut lo = f64::NEG_INFINITY;
    let mut hi = f64::INFINITY;
    let mut declared = false;
    let mut idx = 0;
    for (group, &(e_g, r_g)) in groups.iter().zip(group_src) {
        for cell in &group.cells {
            let (e_k, r_k) = lines[idx];
            idx += 1;
            let Some((c_lo, c_hi)) = cell.model.current_window(
                chem,
                cell.eff_r0_factor(),
                cell.eff_capacity_ah(cap_ah),
                dt,
            ) else {
                continue;
            };
            declared = true;
            let offset = (e_k - e_g) / r_k;
            let slope = r_g / r_k;
            lo = lo.max((c_lo - offset) / slope);
            hi = hi.min((c_hi - offset) / slope);
        }
    }
    (declared && lo.is_finite() && hi.is_finite() && lo <= hi).then(|| (lo.min(0.0), hi.max(0.0)))
}

/// Check a [`BmsConfig`]'s numeric ranges and probe positions.
fn validate_bms(bms: &BmsConfig, series: u16, parallel: u16) -> Result<(), BuildError> {
    let checks: [(&'static str, f64, &'static str, bool); 6] = [
        (
            "current_offset_a",
            bms.current_offset_a,
            "must be finite",
            bms.current_offset_a.is_finite(),
        ),
        (
            "current_noise_sigma_a",
            bms.current_noise_sigma_a,
            "must be finite and >= 0",
            bms.current_noise_sigma_a.is_finite() && bms.current_noise_sigma_a >= 0.0,
        ),
        (
            "rest_current_threshold_a",
            bms.rest_current_threshold_a,
            "must be finite and >= 0",
            bms.rest_current_threshold_a.is_finite() && bms.rest_current_threshold_a >= 0.0,
        ),
        (
            "rest_time_for_ocv_s",
            bms.rest_time_for_ocv_s,
            "must be finite and >= 0",
            bms.rest_time_for_ocv_s.is_finite() && bms.rest_time_for_ocv_s >= 0.0,
        ),
        (
            "ocv_correction_gain",
            bms.ocv_correction_gain,
            "must be in [0, 1]",
            (0.0..=1.0).contains(&bms.ocv_correction_gain),
        ),
        (
            "min_ocv_slope_v_per_soc",
            bms.min_ocv_slope_v_per_soc,
            "must be finite and >= 0",
            bms.min_ocv_slope_v_per_soc.is_finite() && bms.min_ocv_slope_v_per_soc >= 0.0,
        ),
    ];
    for (field, value, reason, ok) in checks {
        if !ok {
            return Err(BuildError::BadBmsConfig {
                field,
                reason,
                value,
            });
        }
    }
    if let Some(bal) = bms.balancing {
        if !(bal.bleed_r_ohms.is_finite() && bal.bleed_r_ohms > 0.0) {
            return Err(BuildError::BadBmsConfig {
                field: "balancing.bleed_r_ohms",
                reason: "must be finite and > 0",
                value: bal.bleed_r_ohms,
            });
        }
        if !bal.v_threshold_v.is_finite() {
            return Err(BuildError::BadBmsConfig {
                field: "balancing.v_threshold_v",
                reason: "must be finite",
                value: bal.v_threshold_v,
            });
        }
        // Same rule, and the same reason, as the protection bands below: a negative or
        // non-finite band inverts or poisons the Schmitt trigger's release. Zero is
        // allowed and meaningful — it is the bare comparator.
        if !(bal.v_release_band_v.is_finite() && bal.v_release_band_v >= 0.0) {
            return Err(BuildError::BadBmsConfig {
                field: "balancing.v_release_band_v",
                reason: "must be finite and >= 0",
                value: bal.v_release_band_v,
            });
        }
    }
    if let Some(prot) = bms.protection {
        let margins: [(&'static str, f64); 4] = [
            ("protection.v_hard_margin_v", prot.v_hard_margin_v),
            ("protection.t_hard_margin_k", prot.t_hard_margin_k),
            // Same rule as the hard margins, and for the same reason: a negative or
            // non-finite band would invert or poison the Schmitt trigger's release.
            // Zero is allowed and meaningful — it is the bare comparator.
            ("protection.v_release_band_v", prot.v_release_band_v),
            ("protection.t_release_band_k", prot.t_release_band_k),
        ];
        for (field, value) in margins {
            if !(value.is_finite() && value >= 0.0) {
                return Err(BuildError::BadBmsConfig {
                    field,
                    reason: "must be finite and >= 0",
                    value,
                });
            }
        }
    }
    // `initial_soc_error` is deliberately unconstrained beyond finiteness: a BMS may
    // legitimately boot believing something absurd, and the estimate is clamped to
    // [0, 1] anyway.
    if !bms.initial_soc_error.is_finite() {
        return Err(BuildError::BadBmsConfig {
            field: "initial_soc_error",
            reason: "must be finite",
            value: bms.initial_soc_error,
        });
    }
    if let crate::bms::EstimatorConfig::Ekf(ekf) = bms.estimator {
        let checks: [(&'static str, f64, &'static str, bool); 3] = [
            (
                "estimator.Ekf.current_sigma_a",
                ekf.current_sigma_a,
                "must be finite and >= 0",
                ekf.current_sigma_a.is_finite() && ekf.current_sigma_a >= 0.0,
            ),
            (
                "estimator.Ekf.voltage_sigma_v",
                ekf.voltage_sigma_v,
                "must be finite and > 0",
                ekf.voltage_sigma_v.is_finite() && ekf.voltage_sigma_v > 0.0,
            ),
            (
                "estimator.Ekf.initial_soc_sigma",
                ekf.initial_soc_sigma,
                "must be finite and >= 0",
                ekf.initial_soc_sigma.is_finite() && ekf.initial_soc_sigma >= 0.0,
            ),
        ];
        for (field, value, reason, ok) in checks {
            if !ok {
                return Err(BuildError::BadBmsConfig {
                    field,
                    reason,
                    value,
                });
            }
        }
        // The filter's resistance and OCV tables are read at a temperature, and the
        // only temperature the BMS may know is a probe's. A fallback would have to be a
        // guess or a read of ground truth, so the configuration is refused instead.
        if bms.temp_probes.is_empty() {
            return Err(BuildError::BadBmsConfig {
                field: "temp_probes",
                reason: "must name at least one probe when estimator is Ekf",
                value: 0.0,
            });
        }
    }
    for (index, &(s, p)) in bms.temp_probes.iter().enumerate() {
        if s >= series || p >= parallel {
            return Err(BuildError::BadTempProbe {
                index,
                s,
                p,
                series,
                parallel,
            });
        }
    }
    Ok(())
}

/// Lower bound on a scatter factor. A Gaussian has unbounded tails; a factor at or
/// below zero would divide by zero in the group solve (`1/R`) or make coulomb
/// counting blow up, so draws are clamped to this positive floor. It only bites at
/// extreme sigma (realistic manufacturing scatter is a few percent).
const MIN_FACTOR: f64 = 0.05;

/// Draw one cell's `(capacity_factor, r0_factor)` from the pack RNG.
///
/// With no scatter (both sigmas zero) this is exactly `(1.0, 1.0)` and does **not**
/// touch the RNG — a no-scatter pack leaves the RNG at its seed until something
/// genuinely random happens. Otherwise each factor is `1 + σ·z` for an independent
/// standard-normal `z` (Box–Muller), clamped to [`MIN_FACTOR`]. A zero sigma on one
/// axis still yields exactly `1.0` for that axis while the other is perturbed.
fn draw_factors(rng: &mut ChaCha8Rng, scatter: &Scatter) -> (f64, f64) {
    if scatter.capacity_sigma == 0.0 && scatter.r0_sigma == 0.0 {
        return (1.0, 1.0);
    }
    // Box–Muller yields two independent standard normals from two uniforms; use
    // one for each axis so capacity and R0 scatter are independent.
    let (z0, z1) = standard_normal_pair(rng);
    let cap = (1.0 + scatter.capacity_sigma * z0).max(MIN_FACTOR);
    let r0 = (1.0 + scatter.r0_sigma * z1).max(MIN_FACTOR);
    (cap, r0)
}

/// The per-cell memory footprint, pinned.
///
/// # Why a test asserts a `size_of`
/// [`Cell`] is instantiated once per cell, and a 100S10P pack holds a thousand of them in
/// one `Vec` that [`Pack::step`] streams several times per step. Its width is therefore a
/// property of the hot loop, not a curiosity — and it is the one property of that loop
/// this repo can measure *exactly*, on any machine, in any CPU state. Every timing number
/// in `docs/plans/pack-step-perf.md` is a ratio hedged against a bimodal box; these are
/// not.
///
/// This exists because the width regressed silently for two whole phases. Adding
/// [`CellModel::Spm`] (Phase 6) and [`CellModel::Dfn`] (Phase 7) widened the enum to its
/// largest variant, so every equivalent-circuit cell in every pack began carrying 136
/// bytes of model slot where [`crate::ecm::EcmState`] needed 48 (40 today, once `v_rc`
/// came off the heap at [`SNAPSHOT_VERSION`] 16). Both phases measured their
/// own cost carefully and both correctly found the ECM path unchanged *in instructions* —
/// enum width is not an instruction, and nothing was looking at it. See
/// `docs/plans/cell-size.md`.
///
/// Pinned only on 64-bit targets: `sim-wasm` builds this crate for `wasm32`, where `usize`
/// and every `Vec` are half as wide, so a pin that fired there would be asserting the
/// target rather than the layout.
#[cfg(all(test, target_pointer_width = "64"))]
mod cell_footprint {
    use super::*;
    use crate::aging::CellAging;
    use crate::dfn::DfnState;
    use crate::ecm::EcmState;
    use crate::spm::SpmState;
    use std::mem::size_of;

    /// **The load-bearing one**, and every future [`CellModel`] variant has to answer to
    /// it.
    ///
    /// An enum is as wide as its largest variant, so a variant that carries a large state
    /// inline taxes every cell of every *other* model. Boxing costs that model one
    /// dependent load per access — nothing against a porous step (≈ 1 µs per cell for
    /// `Spm` at 20 shells, ≈ 180 µs for `Dfn`), and the entire per-cell budget of an
    /// equivalent circuit (tens of nanoseconds).
    ///
    /// Stated as a *relation*, not a number, so it keeps meaning what it means when
    /// [`EcmState`] itself changes: the slot may cost what the cheapest model needs plus a
    /// discriminant, and no more.
    #[test]
    fn no_variant_widens_the_model_slot_beyond_the_equivalent_circuit() {
        let slot = size_of::<CellModel>();
        let ecm = size_of::<EcmState>();
        let budget = ecm + size_of::<usize>();
        assert!(
            slot <= budget,
            "CellModel is {slot} B against a budget of {budget} B (EcmState {ecm} B + one \
             discriminant word). A variant is carrying its state inline and charging it to \
             every ECM cell in every pack. Box it — see docs/plans/cell-size.md."
        );
    }

    /// The exact widths, so growth shows up in a diff instead of being inferred later.
    ///
    /// A failure here is not automatically a defect — per-cell state gets added on
    /// purpose, four times in Phase 3 alone. It is a prompt to price the addition against
    /// the cell count and to write the new number down.
    #[test]
    fn the_per_cell_widths_are_what_the_accounting_says() {
        // The parts of `Cell`, largest first. The remaining 24 B are three bare `f64`s on
        // `Cell` itself: `capacity_factor`, `r0_factor`, `shunt_g`.
        //
        //   88 + 64 + 16 + 24 = 192, with no padding left over to hide anything in.
        assert_eq!(size_of::<CellAging>(), 88, "CellAging");
        assert_eq!(
            size_of::<CellModel>(),
            64,
            "CellModel = 8 tag + 56 EcmState"
        );
        assert_eq!(size_of::<CellRunaway>(), 16, "CellRunaway");
        assert_eq!(size_of::<Cell>(), 192, "Cell");

        // The states behind the slot. `SpmState` and `DfnState` are boxed, which is what
        // keeps the two lines above independent of these two.
        //
        // `EcmState` is 56: 40 after `v_rc` came off the heap at SNAPSHOT_VERSION 16, plus
        // the `depletion` f64 at v17 and the `hysteresis` f64 at v18. Those are the prices
        // the diffusion overpotential and the OCV hysteresis pay, and each was priced
        // rather than discovered — this test exists to make an addition like them show up
        // in a diff. One `f64` per cell is 8 KB on a 1000-cell pack, so the two together
        // have cost a pack that size 16 KB, and `CellModel` stays inside
        // `no_variant_widens_the_model_slot_beyond_the_equivalent_circuit`'s budget because
        // that budget is stated as a *relation* to `EcmState` rather than as a number,
        // which is the property it was written to have.
        //
        // The v18 addition is paid by every ECM cell including the ones whose chemistry has
        // no `[hysteresis]` section, which is the standing cost of `EcmState` being one
        // struct rather than a variant per feature. It buys the `Option` being a *path*
        // instead of a multiplier, which is what makes "no existing trajectory moves" a
        // structural claim; the alternative trades 8 B per cell for a per-cell branch on
        // the solve's hot path and a second serde shape. See
        // `docs/plans/phase-8-slice-c-hysteresis.md`.
        assert_eq!(size_of::<EcmState>(), 56, "EcmState");
        // `SpmState` is 80 since SNAPSHOT_VERSION 22: `soc_deficit` and `i_reversal_last`,
        // the charge a single-particle cell carries past its edge and the share of its last
        // current that went there (`docs/plans/porous-reversal.md`). Boxed, so the 16 B
        // land on the heap block of the cells that have the model and on no `Cell`. 96 since
        // SNAPSHOT_VERSION 26: `film_thickness_m`, an `Option<f64>` (16 B, a tag and its
        // padding before the value), the SEI film's state (`docs/plans/phase-10-sei.md`).
        // Paid by every `Spm` cell, filmed or not, on the heap block alone. 128 since
        // SNAPSHOT_VERSION 31: `metal_mol`, `oxidised_mol`, `i_deposit_last` and
        // `i_oxidise_last`, four `f64`s — the lithium deposited past full, the electrolyte
        // oxidised, and the share of the last current each outlet took
        // (`docs/plans/phase-13-past-full.md`). On the heap block alone again: 32 KB on a
        // 1000-cell `Spm` pack, and nothing on any `Cell`.
        assert_eq!(size_of::<SpmState>(), 128, "SpmState");
        // `DfnState` is 144 since SNAPSHOT_VERSION 23: `soc_deficit`, the `Dfn`'s half of
        // `docs/plans/porous-reversal.md`. Boxed, like `SpmState`. 168 since
        // SNAPSHOT_VERSION 27: `film_thickness_m`, an `Option<Vec<f64>>` (24 B, the `Vec`'s
        // own pointer is the `None`), one film per negative node (`docs/plans/phase-10-sei.md`,
        // slice D). Paid by every `Dfn` cell, on the heap block alone. 216 since
        // SNAPSHOT_VERSION 29: `plating`, an `Option<PlatedLithium>` (48 B, two `Vec`s, the
        // first one's pointer the `None`), the plated-lithium stores
        // (`docs/plans/phase-12-plating.md`). Paid by every `Dfn` cell, plating or not, on
        // the heap block alone. 248 since SNAPSHOT_VERSION 33: `metal_mol_m2`, a `Vec<f64>`
        // (24 B), and `oxidised_mol`, what a cell charged past full deposited and oxidised
        // (`docs/plans/phase-13-slice-c-dfn.md`). On the heap block alone again.
        assert_eq!(size_of::<DfnState>(), 248, "DfnState");
    }
}
