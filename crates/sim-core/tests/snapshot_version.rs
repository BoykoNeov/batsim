//! The bump where `Snapshot::version` finally does its job.
//!
//! # The caveat this file retires
//! Every `SNAPSHOT_VERSION` note from v3 to v9 carries the same sentence:
//!
//! > Note what actually rejects an older snapshot here: the layout change, at
//! > deserialization. **The version check never sees those bytes.**
//!
//! Under a self-describing-by-order format every one of those bumps came with a
//! structural change, so an older blob failed to *deserialize* long before
//! `Pack::restore` looked at its version field. The check was correct and untested,
//! and each note said so.
//!
//! v10 was different, and v11 was different in exactly the same way. Adding a variant to
//! an externally-tagged enum does not change how the *existing* variants serialize —
//! `CellModel::Spm` at v10, `CellModel::Dfn` at v11 — and the chemistry's `[spm]` and
//! `[dfn]` sections are both optional, so the older blob is **still structurally valid**
//! at the newer version. It would restore into a working pack whose semantics this build
//! no longer guarantees, and `Pack::restore`'s version check is the only thing standing
//! there.
//!
//! # The pair moves with the bump, rather than being renumbered
//! This file used to pin v9 -> v10, then v10 -> v11, v11 -> v12, v12 -> v13, v13 -> v14,
//! v14 -> v15, v15 -> v16, v16 -> v17, v17 -> v18, v18 -> v19, v19 -> v20, v20 -> v21 and
//! v21 -> v22, each time carrying an assertion that a later bump needs its own pair. This is
//! the v22 -> v23 pair, and it was re-argued rather than renamed.
//!
//! **The v21 -> v22 pair could not be kept alongside this one**, on the same terms every
//! retirement here has been made: [`retagged`] fabricates a stale blob by writing *this
//! build's* bytes under a fake tag, and the only tag those bytes can honestly wear is the
//! previous version's, not one two back. As at the last four bumps the retirement is
//! **not** structural — see the v23 section below, which is the fifth bump running where
//! the fixture's bytes do not change at all.
//!
//! # v23: one `f64` appended to the `Dfn` state, the v22 slide one model over
//! v23 adds `soc_deficit` to `DfnState`. This fixture is an equivalent-circuit pack, so the
//! pair below is the real case for the fifth bump running. The other half is
//! [`a_v22_shaped_dfn_state_misparses_at_v23`]: the reader takes the `f64` after a v22
//! cell's `tangent` — its `capacity_factor` — as its deficit, quietly.
//!
//! # v22: two `f64`s appended to the single-particle state, and the slide is quiet
//! v22 adds `soc_deficit` and `i_reversal_last` to `SpmState`. See
//! `docs/plans/porous-reversal.md`.
//!
//! This fixture is an equivalent-circuit pack, so its bytes do not move and the pair below
//! is the real case for the fourth bump running — still a fact about the fixture.
//!
//! The other half is [`a_v21_shaped_spm_state_misparses_at_v22`]. A boxed state is
//! serialized inline, positionally, so the reader takes the two `f64`s after a v21 cell's
//! `i_last` — the cell's own `capacity_factor` and `r0_factor` — as the new fields. Any
//! eight bytes are an `f64`, so nothing errors at the field: a scatter-free cell comes back
//! carrying a deficit of exactly `1.0`, its whole capacity over-drained. Quiet, structural,
//! and value-independent, which is the v21 shape reached through the cell state rather than
//! the chemistry.
//!
//! # v21: one bare `f64` behind an `Option`, and the stale blob is quiet either way
//! v21 adds `ChemistryParams::charge_acceptance`, an optional section holding a single
//! `f64`, between `hysteresis` and `aging`. See `docs/plans/charge-acceptance.md`.
//!
//! This fixture's chemistry does not declare it, so its bytes do not move and the pair
//! below is the real case — the third bump running, and still a fact about the fixture.
//!
//! The other half is [`a_v20_shaped_chemistry_tail_misparses_at_v21`], and it is the first
//! sibling in this file whose outcome does **not** depend on a value. The reader takes
//! `aging`'s presence byte as the section's, as at v20; but where v20's payload was a table
//! whose length prefix came out of a `f64` and failed, v21's payload *is* a `f64`, and any
//! eight bytes are one. A chemistry with `[aging]` therefore parses its `cal_pre_exp` into
//! the taper onset and carries on displaced; one without slides as at v20. Quiet in both
//! directions, which is the v16 hazard reached by the v20 mechanism.
//!
//! # v19: the fixture's bytes do not move, and the version field is the only thing left
//! v19 changes `SafetyParams`, not the cell state: `t_plating_min_k` and
//! `plating_c_threshold` become `Option<f64>`, so a chemistry can say it has **no plating
//! mechanism** by omitting them rather than by spelling "never" as an absurdly low
//! temperature. See `docs/plans/plating-absence.md`.
//!
//! The chemistry is serialized inside every snapshot, so that is a layout change and it
//! takes the bump. But this file's fixture chemistry has **`safety: None`**, and an absent
//! `Option` writes one tag byte whatever is inside it — so a snapshot of this pack is
//! byte-for-byte identical at v18 and at v19. That is the v10/v11 situation returning after
//! three bumps of "the stale blob does not parse at all": a genuine v18 blob of *this* pack
//! is structurally valid here, would restore into a working pack, and the only thing
//! standing between it and a build it was not written for is `Pack::restore`'s version
//! check. The pair below is therefore not a fabrication standing in for the real case — for
//! this fixture it **is** the real case.
//!
//! A pack whose chemistry *does* carry `[safety]` is the other half, and it is a
//! field-level measurement rather than a claim:
//! [`a_v18_shaped_safety_section_does_not_parse_at_v19`]. What it found is that loudness
//! there is **value-dependent**, which is a property no earlier bump in this file had had.
//!
//! # v20: the same shape a second time, and the deciding byte is in the next field
//! v20 appends `width_over_soc` to `HysteresisParams`, so a cell whose resting-voltage
//! memory is wider at one end of its range than the other can say so. See
//! `docs/plans/hysteresis-width-over-soc.md`.
//!
//! This fixture's chemistry has **`hysteresis: None`**, so once again its bytes do not move
//! and the pair below is the real case rather than a fabrication — the second bump running
//! where that is true, which is a fact about the fixture and not a trend.
//!
//! The other half is [`a_v19_shaped_hysteresis_section_does_not_parse_at_v20`], and it is
//! value-dependent like v19's, for a **different** reason worth keeping the two apart for.
//! At v19 the deciding byte was the low mantissa byte of a number *inside* the section that
//! changed. At v20 the new field is appended at the section's end, so the byte the reader
//! takes as its presence tag belongs to the **next field of the enclosing struct** —
//! `ChemistryParams::aging`, itself an `Option`. Whether a stale blob is loud is therefore
//! decided by whether the chemistry ages, which is not a property of the section that
//! changed at all.
//!
//! # v16 is the first bump since v11 whose stale blob stays aligned, and the failure is
//! # silent rather than loud
//! v14 and v15 had no structurally-valid stale blob at all (below). v16's is the opposite
//! case and the more dangerous one: under `bincode` a one-pair `Vec<f64>` is an 8-byte
//! length followed by one 8-byte value, and `[f64; 2]` is two 8-byte values — **the same
//! sixteen bytes**. So a v15 field does not fail to parse at v16; it parses, into a
//! subnormal `5e-324` where the length was and the real overpotential shifted one slot
//! along. [`the_v15_v_rc_bytes_reinterpret_rather_than_fail`] demonstrates that at the
//! field level, which is the level it can honestly be demonstrated at: fabricating a whole
//! v15 *snapshot* would mean inserting a length prefix at four unlocated offsets, so this
//! file does not claim the whole-blob case and the version note does not either.
//!
//! That test is kept even though the bump it describes is now two behind, because the
//! [`SNAPSHOT_VERSION`] note for v16 still leans on it and because it is the only
//! demonstration in the tree of the quiet failure mode. It costs nothing: it constructs
//! its own bytes and touches no fixture.
//!
//! # v17 flipped the answer back, and v18 keeps it there — asserted, not described
//! v17 added a sixth `f64` to every `EcmState` and v18 adds a seventh. `bincode` writes
//! struct fields positionally with no framing, so a v17 cell state is eight bytes short of
//! what v18 reads and there is no arrangement of a v17 pack whose bytes parse here — the
//! v14/v15 situation, reached by the v14/v15 mechanism.
//! [`a_v17_shaped_cell_state_does_not_parse_at_v18`] is the sibling of the v15 field test
//! above and asserts the opposite outcome, so that "v18 is loud where v16 was quiet" is a
//! measurement in this file rather than a claim repeated from the version note. It also
//! keeps the v16-shaped case, which still fails and for the same reason at one more field
//! of distance — a free assertion, and the one that would notice a future edit reordering
//! the struct rather than appending to it.
//!
//! **The answer changed with three consecutive bumps and has now held for two**, which is
//! the standing reason a pair here is never renumbered: a held answer is still a fact about
//! one specific layout change, and v18's is not v17's.
//!
//! # What v18 does *not* inherit from v17, and it is the interesting half
//! Both bumps are semantic as well as structural, but their `#[serde(default)]` stories are
//! opposite at the one place it matters. v17's `depletion` defaults to `0.0`, which is the
//! *correct* reading for a pack that has been resting — the field decays in time. v18's
//! `hysteresis` decays in **charge moved**, so a rested pack is exactly where the default
//! is most wrong: a charged-and-rested pack restored at `0.0` comes back sourcing
//! `hysteresis.scale_v` below the one that was saved. The case v14 and v17 could point at
//! as safe is the case this bump cannot. That is argued at the field and at
//! [`SNAPSHOT_VERSION`], and it is why `hysteresis.rs` takes its snapshot **after a rest**
//! rather than under load.
//!
//! # v14 and v15 have no structurally-valid stale blob at all, and that is stated rather
//! # than papered over
//! v12 and v13 could each name a configuration — `bms: None` — whose old bytes were, field
//! for field, what the new build writes, so that the version field was demonstrably the
//! thing doing the refusing. **v14 could not**, and **v15 cannot either.** v14 added
//! `soc_deficit` to every `EcmState` *and* a required `[reversal]` section to
//! `ChemistryParams`; v15 adds a required `fade_per_ah` to that same section, plus two
//! accumulators to every cell's aging state. The chemistry is serialized inside every
//! snapshot whatever cell model the pack runs, and `bincode` writes struct fields in
//! declaration order with no framing (the same fact [`snapshot_bytes`] relies on to find
//! the version tag), so a v14 blob is one `f64` short of what a v15 build reads and there
//! is no arrangement of a v14 pack whose bytes parse here. A genuine v14 blob fails at
//! *deserialization* — the pre-v10 situation — and the version check never sees it.
//!
//! **The v15 argument is inherited on purpose, and the inheritance is checked rather than
//! assumed.** It is the same *mechanism* as v14's (a required field with no
//! `#[serde(default)]` inside a struct every snapshot carries), so the conclusion carries;
//! what does not carry is v14's reason for the field being required. There, a default would
//! have been an unlabeled physical constant. Here a default of `0.0` exists and is even
//! semantically harmless for a restore — a v14 pack accrued no over-discharge damage — and
//! the field is required anyway, because the value it would supply to a *fresh* chemistry
//! file is "over-discharge is free", which is the defect v15 exists to remove. Same
//! conclusion, different argument; see `docs/plans/reversal-damage.md`.
//!
//! **So what the pair below still proves, and what it no longer does.** It still proves
//! the check is wired and decides on the outer tag alone: the bytes are this build's own,
//! retagged, so the two arms differ in nothing else. It does **not** prove that a
//! real v14 snapshot meets the version check rather than the deserializer — at v15 it
//! meets the deserializer, and no fixture can change that. Recorded because the file's
//! earlier sections claim the stronger thing for the bumps that earned it, and a reader
//! renumbering this test for v16 needs to know which of the two claims they are
//! inheriting.
//!
//! # The fixture is an equivalent-circuit pack, deliberately
//! Not an SPM or DFN one. The hazard is a snapshot an **older build could actually have
//! written**, and the plainest such pack is the one whose state the bump is about.
//!
//! # Why one assertion is not enough
//! "A blob tagged 9 is rejected" proves nothing on its own: it is satisfied equally
//! by the version check and by deserialization failing for an unrelated reason, which
//! is exactly the ambiguity the notes above complain about. So the test below uses
//! the **same bytes** with the version field and nothing else different. One tag must
//! be rejected and the other must restore; together they isolate the field.

use sim_core::chem::{
    CellLimits, ChemMeta, ChemistryParams, OcvTable, R0Table, RcPair, ThermalParams,
};
use sim_core::{
    CellModelConfig, Demand, Env, Pack, PackConfig, RestoreError, Scatter, Snapshot, ThermalConfig,
    SNAPSHOT_VERSION,
};

/// A minimal equivalent-circuit chemistry. Nothing here is physical — the pack only
/// has to run far enough to produce a snapshot with something in it.
fn chem() -> ChemistryParams {
    ChemistryParams {
        diffusion: None,
        hysteresis: None,
        charge_acceptance: None,
        reversal: sim_core::ReversalParams {
            v_per_soc: 100.0,
            floor_v: 0.0,
            // Zero: this file's chemistry pays nothing for over-discharge, so its
            // trajectories are the ones this slice must not move. See
            // `docs/plans/reversal-damage.md`.
            fade_per_ah: 0.0,
        },
        aging: None,
        safety: None,
        spm: None,
        dfn: None,
        thermal: ThermalParams {
            heat_capacity_j_per_k: 95.0,
            h_area_w_per_k: 0.35,
        },
        meta: ChemMeta {
            id: "sv".into(),
            name: "Snapshot-version test cell".into(),
            provenance: "snapshot version test — not physical".into(),
        },
        cell: CellLimits {
            capacity_ah: 2.5,
            v_max: 3.65,
            v_min: 2.0,
            max_charge_c: 2.0,
            max_discharge_c: 3.0,
            t_charge_min_k: 273.15,
            t_max_k: 333.15,
        },
        ocv: OcvTable {
            docv_dt_v_per_k: None,
            t_ref_k: None,
            soc: vec![0.0, 1.0],
            volts: vec![3.0, 3.5],
        },
        r0: R0Table {
            soc: vec![0.0, 1.0],
            temp_k: vec![298.15],
            ohms: vec![vec![0.02], vec![0.02]],
            rc_t_ref_k: None,
        },
        rc: vec![RcPair {
            r_ohms: 0.010,
            c_farad: 2000.0,
        }],
    }
}

/// Serialized bytes of a snapshot of a pack that has actually run.
///
/// bincode writes struct fields in declaration order with no framing, and
/// `Snapshot`'s first field is `version: u32`, so the tag is the first four bytes
/// little-endian. That is an assumption about the *format*, not about the type, and
/// [`retagged`] checks it by reading the value back rather than trusting it.
fn snapshot_bytes() -> Vec<u8> {
    let config = PackConfig {
        series: 2,
        parallel: 2,
        initial_soc: 0.6,
        initial_temp_k: 298.15,
        seed: 11,
        scatter: Scatter::default(),
        thermal: ThermalConfig::Isothermal,
        bms: None,
        aging: None,
        cell_model: CellModelConfig::Ecm,
    };
    let mut pack = Pack::new(&config, chem()).expect("the pack builds");
    let env = Env {
        t_ambient: 298.15,
        t_coolant: None,
    };
    for _ in 0..30 {
        pack.step(1.0, Demand::Current(4.0), &env);
    }
    bincode::serialize(&pack.snapshot()).expect("the snapshot serializes")
}

/// Retag a serialized snapshot, and confirm the retag landed where it was aimed.
fn retagged(bytes: &[u8], version: u32) -> Snapshot {
    let mut bytes = bytes.to_vec();
    bytes[0..4].copy_from_slice(&version.to_le_bytes());
    let snapshot: Snapshot =
        bincode::deserialize(&bytes).expect("a retagged snapshot is still structurally valid");
    assert_eq!(
        snapshot.version, version,
        "the version field is not where this test thinks it is, so neither assertion \
         below means what it says — re-derive the offset before trusting either"
    );
    snapshot
}

/// A v32-tagged snapshot is rejected by the version check, and the **same bytes**
/// tagged v33 restore.
///
/// The pair is the test. Alone, the rejection is indistinguishable from
/// deserialization failing; alone, the acceptance says only that the fixture is
/// well-formed. Together they say the version field, and only the version field,
/// decided.
///
/// **At this bump the retag is the real case**: v33 appends two fields to the `Dfn` state
/// (Phase 13 slice C, `docs/plans/phase-13-slice-c-dfn.md`), and this fixture is an
/// equivalent-circuit pack, so its bytes are a v32 build's exactly. The stale blob v33 does move
/// is measured at its field by [`a_v32_shaped_dfn_state_fails_at_its_metal`]. (At v29 to v32 the
/// same held; at v28 this pair was a stand-in: every chemistry's `[r0]` table moved, see
/// [`a_v27_shaped_chemistry_fails_at_its_r0_table`].)
#[test]
fn the_version_field_is_what_rejects_a_v32_snapshot() {
    assert_eq!(
        SNAPSHOT_VERSION, 33,
        "this test is written against the v32 -> v33 bump specifically. A later bump \
         needs its own pair rather than this one renumbered: what a stale blob does under \
         the new layout is a fact about that layout change, and the answer has flipped \
         across this file's history — v15 'it does not parse at all', v16 'it parses, \
         wrongly and silently', v17 and v18 back to 'it does not parse at all', v19 to \
         v27 'for this fixture it parses fine and the version field is all there is' with \
         a model-specific sibling for each, v28 'it does not parse at all, at the r0 \
         table, for every chemistry', and v29 to v33 back to 'the version field is all \
         there is' for this fixture. A renumbered assertion cannot inherit any of them."
    );
    let bytes = snapshot_bytes();

    let stale = retagged(&bytes, 32);
    assert_eq!(
        Pack::restore(&stale),
        Err(RestoreError::VersionMismatch {
            found: 32,
            expected: SNAPSHOT_VERSION,
        }),
        "a v32-tagged snapshot must be refused"
    );

    let current = retagged(&bytes, SNAPSHOT_VERSION);
    let restored = Pack::restore(&current).expect(
        "the identical bytes at the current version must restore — if this fails, the          rejection above was deserialization rather than the version check, and the          bump is still untested",
    );
    assert_eq!(restored.series(), 2);
    assert_eq!(restored.parallel(), 2);
}

/// A v27 chemistry at v28 fails at its `[r0]` table, with one RC pair or two.
///
/// v28 closes [`sim_core::chem`]'s `R0Table` on `rc_t_ref_k: Option<f64>`, and `[[rc]]`
/// follows it in `ChemistryParams`, so a v27 reader's next bytes are the pair list's `u64`
/// length. Predicted before the run: with two pairs its low byte `2` is not an `Option`
/// tag and the read fails at the field; with one, `1` reads as `Some`, the next eight bytes
/// (seven zero length bytes and the first pair's first byte) as a temperature, and the
/// pair list's length then comes out of the first pair's remaining bytes, far past the
/// end. Every chemistry has an `[r0]` table, and it precedes `[spm]` and `[dfn]`, so the
/// slice's other two fields are never reached by a stale blob.
#[test]
fn a_v27_shaped_chemistry_fails_at_its_r0_table() {
    for pairs in [1usize, 2] {
        let mut c = chem();
        c.rc.truncate(1);
        if pairs == 2 {
            c.rc.push(c.rc[0]);
        }
        let full = bincode::serialize(&c).expect("the chemistry serializes");
        let r0 = bincode::serialize(&c.r0).expect("the table serializes");
        assert_eq!(r0.last(), Some(&0), "a v28 table ends on its `None` tag");
        let at = full
            .windows(r0.len())
            .position(|w| w == r0.as_slice())
            .expect("the table's bytes appear inside the chemistry's");
        let mut v27 = full.clone();
        v27.remove(at + r0.len() - 1);
        assert!(
            bincode::deserialize::<ChemistryParams>(&v27).is_err(),
            "a v27-shaped chemistry with {pairs} RC pair(s) parsed at v28"
        );
    }
}

/// A v15 `v_rc` field does not fail to parse at v16 — it parses into the wrong numbers.
///
/// This is why v16's version check is load-bearing in a way v14's and v15's were not, and
/// it is asserted rather than reasoned about because the module doc and the
/// [`SNAPSHOT_VERSION`] note both lean on it. `bincode` writes a sequence as a `u64`
/// length followed by its elements, so a one-pair `v_rc` was `[1u64][x]` — sixteen bytes,
/// which is exactly what `[f64; 2]` reads. Nothing runs off the end and nothing errors;
/// the length is reinterpreted as a subnormal and the real overpotential lands in the
/// second slot.
///
/// **Scope, deliberately narrow.** This is the *field*, not a snapshot. Fabricating a
/// whole v15 blob would mean inserting a length prefix at every cell's `v_rc` offset, and
/// this file has no way to locate those offsets that is not a guess — so the wider claim
/// is not made anywhere. What is proven here is the mechanism: silent reinterpretation is
/// available at v16, which is the property that makes an unguarded restore dangerous.
///
/// The two-pair case is stated for contrast and not asserted: `[2u64][a][b]` is
/// twenty-four bytes against sixteen read, so it desynchronises everything after it and
/// fails loudly. It is the one-pair case — every chemistry this repo ships — that is
/// quiet.
#[test]
fn the_v15_v_rc_bytes_reinterpret_rather_than_fail() {
    // A v15 one-pair `v_rc`, in the bytes a v15 build would have written for it.
    let v15 = bincode::serialize(&vec![0.012_f64]).expect("a Vec<f64> serializes");
    assert_eq!(
        v15.len(),
        16,
        "8-byte length prefix plus one 8-byte element"
    );

    let v16: [f64; 2] = bincode::deserialize(&v15)
        .expect("the same sixteen bytes are a valid `[f64; 2]` — that is the whole hazard");

    assert_eq!(
        v16[0],
        f64::from_bits(1),
        "the length prefix becomes a subnormal overpotential, not an error"
    );
    assert_eq!(
        v16[1], 0.012,
        "and the real overpotential has slid one slot along"
    );
    assert_ne!(
        v16[0], 0.0,
        "if this ever becomes zero the reinterpretation is harmless and this test, the \
         module's v16 section and the SNAPSHOT_VERSION note all overstate the hazard"
    );
}

/// The check reads the snapshot's own tag, and nothing else.
///
/// `Pack` carries a `version` field too, and `Snapshot::version` is documented as
/// mirroring it — but [`Pack::restore`] consults only the outer one. That is the
/// right choice (it is the field an adapter can read before committing to a restore)
/// and it means the inner copy is redundant rather than a second line of defence.
/// Pinned here so nobody later reads the pair as belt-and-braces: retagging the
/// outer field alone is enough to change the verdict, which it would not be if the
/// inner copy were also checked.
#[test]
fn only_the_outer_version_tag_is_consulted() {
    let bytes = snapshot_bytes();
    // Both blobs carry an inner `Pack.version` of 19, because that is what this
    // build wrote. Only the outer tag differs, and only the outer tag decides.
    assert!(Pack::restore(&retagged(&bytes, 18)).is_err());
    assert!(Pack::restore(&retagged(&bytes, SNAPSHOT_VERSION)).is_ok());
}

/// A v17 cell state does not parse at v18 — and that is the *reassuring* direction.
///
/// **v19 did not touch `EcmState`**, so this test's subject is the previous bump and its
/// assertions are unchanged: what it deserializes into is still the current cell state, and
/// a v17-shaped one is still eight bytes short of it. It is kept for the reason the v16
/// shape below is kept — it is the assertion that would notice a future edit *reordering*
/// the struct — and it is deliberately not renumbered, because renaming it to v19 would
/// claim it measures a layout change it has nothing to do with.
///
/// The sibling of [`the_v15_v_rc_bytes_reinterpret_rather_than_fail`], asserting the
/// opposite outcome, because the two bumps are opposite cases and the module's claim that
/// v18 is "the v14/v15 situation" should be checked rather than repeated. v16's stale field
/// stayed byte-aligned and was silently reinterpreted; v18 adds an `f64` to a struct
/// `bincode` writes positionally with no framing, so a v17 `EcmState` is eight bytes short
/// of what v18 reads. Nothing can be misread — only refused.
///
/// **This is the field, not a snapshot**, on the same terms and for the same reason its
/// sibling is: there is no non-guessing way to locate every cell's state inside a blob.
/// What is proven is the mechanism — a v17-shaped cell state cannot be mistaken for a v18
/// one — which is what makes the version check belt to the deserializer's braces here
/// rather than the only line of defence it was at v16.
///
/// The v16 shape is kept alongside, one field further away and still failing. It costs a
/// line and it is the assertion that would notice a future edit *reordering* `EcmState`
/// rather than appending to it, which is the one edit that could quietly restore v16's
/// hazard.
#[test]
fn a_v17_shaped_cell_state_does_not_parse_at_v18() {
    // A v17 `EcmState`, in the fields a v17 build wrote and in declaration order: `soc`,
    // `soc_deficit`, `v_rc`, `depletion`, `temp_k`. No `hysteresis`.
    let v17 = bincode::serialize(&(0.6_f64, 0.0_f64, [0.012_f64, 0.0_f64], 0.35_f64, 298.15_f64))
        .expect("a v17-shaped cell state serializes");
    assert_eq!(v17.len(), 48, "six f64, positional, no framing");

    let parsed: Result<sim_core::EcmState, _> = bincode::deserialize(&v17);
    assert!(
        parsed.is_err(),
        "a v17 cell state must FAIL to parse at v18, not parse into the wrong numbers. If \
         this ever passes, v18 has v16's silent-reinterpretation hazard and the \
         SNAPSHOT_VERSION note — which claims the loud one — is wrong."
    );

    // And the v16 shape, which is shorter still and fails for the same reason. This is the
    // line that would go green if someone ever inserted a field in the middle rather than
    // appending one at the end.
    let v16 = bincode::serialize(&(0.6_f64, 0.0_f64, [0.012_f64, 0.0_f64], 298.15_f64))
        .expect("a v16-shaped cell state serializes");
    assert_eq!(v16.len(), 40, "five f64, positional, no framing");
    let parsed: Result<sim_core::EcmState, _> = bincode::deserialize(&v16);
    assert!(parsed.is_err(), "a v16 cell state must fail at v18 too");

    // The positive control, so the two failures above are missing fields rather than a
    // broken fixture: those six values plus a seventh are exactly a v18 `EcmState`.
    let v18 = bincode::serialize(&(
        0.6_f64,
        0.0_f64,
        [0.012_f64, 0.0_f64],
        0.35_f64,
        -0.75_f64,
        298.15_f64,
    ))
    .expect("a v18-shaped cell state serializes");
    let state: sim_core::EcmState =
        bincode::deserialize(&v18).expect("seven f64 in declaration order are a v18 EcmState");
    assert_eq!(
        state.depletion, 0.35,
        "the v17 field is the fifth, and the new one did not displace it"
    );
    assert_eq!(
        state.hysteresis, -0.75,
        "the new field is the sixth, not the last"
    );
    assert_eq!(state.temp_k, 298.15);
}

/// A v18-shaped `[safety]` section at v19: **loud for the values every shipped file
/// carries, and quiet for values none of them do.**
///
/// The sibling of [`the_version_field_is_what_rejects_a_v19_snapshot`], which answers this
/// question for a chemistry with **no** `[safety]` section — there the bytes do not change
/// at all and the version check is the only refusal available. This is the other case, and
/// the answer is different, so both are measured rather than one being inferred from the
/// other.
///
/// v19 turns two `f64` fields into `Option<f64>`. `bincode` writes an `Option` as a one-byte
/// tag followed by the payload, and writes struct fields positionally with no framing, so a
/// v18 reader's eight raw bytes are read here as *tag, then something else*. Whether that
/// is loud or quiet depends on **the first byte of the stale `f64`**, which is the low byte
/// of its mantissa:
///
/// * `273.15` — the gate in all three shipped lithium files — begins `0x66`, which is not a
///   valid `Option` tag, so the parse fails immediately. Loud.
/// * `273.0` — a rounder number, and the kind a future file might well carry — begins
///   `0x00`, a valid `None` tag. The parse then consumes one byte where eight were written
///   and everything after it slides. Quiet, in the v16 sense.
///
/// **That value-dependence is the finding**, and it is why the `SNAPSHOT_VERSION` note for
/// v19 does not claim the loud direction the way v17's and v18's do. Nothing shipped is at
/// risk — the check refuses every stale blob regardless — but a reader who takes "a stale
/// safety section cannot be misread" from this bump would be taking it from the values that
/// happen to be in the files today.
///
/// **This is the field, not a snapshot**, on the same terms as its two siblings above:
/// there is no non-guessing way to locate the chemistry's offset inside a blob, so the
/// wider claim is not made here or in the version note.
#[test]
fn a_v18_shaped_safety_section_does_not_parse_at_v19() {
    // A v18 `SafetyParams`, in declaration order and all `f64`: `t_onset_k`, `t_vent_k`,
    // `runaway_energy_j`, `runaway_power_w_at_onset`, `runaway_ea_j_per_mol`,
    // `t_plating_min_k`, `plating_c_threshold`, `plating_fade_per_ah`,
    // `plating_short_hazard_per_ah`, `plating_short_ohms`.
    let v18 = |gate: f64| {
        bincode::serialize(&(
            423.15_f64, 453.15_f64, 60.0e3_f64, 8.0_f64, 1.0e5_f64, gate, 0.4_f64, 2.0e-4_f64,
            1.0e-4_f64, 5.0_f64,
        ))
        .expect("a v18-shaped safety section serializes")
    };

    // The shipped gate. Its low mantissa byte is not 0 or 1, so it cannot be an `Option`
    // tag and the parse dies on it.
    let shipped = v18(273.15);
    assert_eq!(shipped.len(), 80, "ten f64, positional, no framing");
    assert_eq!(
        273.15_f64.to_le_bytes()[0],
        0x66,
        "the loudness below is a fact about this byte; if the constant ever changes so \
         does the verdict"
    );
    let parsed: Result<sim_core::chem::SafetyParams, _> = bincode::deserialize(&shipped);
    assert!(
        parsed.is_err(),
        "a v18 safety section carrying the shipped 273.15 gate must fail to parse at v19"
    );

    // And the quiet case, which is the one worth writing down. A round temperature's low
    // byte is zero — a valid `None` tag — so the same layout change is silently
    // reinterpreted rather than refused.
    assert_eq!(273.0_f64.to_le_bytes()[0], 0x00, "a valid `None` tag");
    let round: sim_core::chem::SafetyParams = bincode::deserialize(&v18(273.0)).expect(
        "a round gate value makes the stale section parse — if this ever errors, the \
         value-dependence documented above and in the v19 SNAPSHOT_VERSION note has gone \
         away and both should be corrected rather than quietly left",
    );
    assert!(
        round.t_plating_min_k.is_none(),
        "the stale temperature has been read as an absent gate: the cell now claims it \
         cannot plate"
    );
    assert_ne!(
        round.plating_fade_per_ah, 2.0e-4,
        "and everything after the gate has slid, which is what makes this the v16 hazard \
         rather than a harmless default"
    );

    // The positive control, so the failure above is the layout and not a broken fixture:
    // the same ten values with the gate written as an `Option` are a v19 section.
    let v19 = bincode::serialize(&(
        423.15_f64,
        453.15_f64,
        60.0e3_f64,
        8.0_f64,
        1.0e5_f64,
        Some(273.15_f64),
        Some(0.4_f64),
        2.0e-4_f64,
        1.0e-4_f64,
        5.0_f64,
    ))
    .expect("a v19-shaped safety section serializes");
    let safety: sim_core::chem::SafetyParams =
        bincode::deserialize(&v19).expect("that is exactly a v19 SafetyParams");
    assert_eq!(safety.t_plating_min_k, Some(273.15));
    assert_eq!(safety.plating_c_threshold, Some(0.4));
    assert_eq!(safety.plating_fade_per_ah, 2.0e-4);
}

/// A v19-shaped `[hysteresis]` section at v20: **loud for a chemistry that declares
/// `[aging]`, quiet for one that does not** — and the byte that decides is not inside the
/// hysteresis section at all.
///
/// The sibling of [`the_version_field_is_what_rejects_a_v19_snapshot`], which answers the
/// case where the chemistry has no `[hysteresis]` and the bytes therefore do not change.
/// This is the other case, and as at v19 the answer differs, so both are measured.
///
/// v20 appends `width_over_soc: Option<HysteresisWidth>` to a struct that was two bare
/// `f64`. `bincode` writes struct fields positionally with no framing, so the tag the v20
/// reader looks for immediately after `gamma` is whatever the v19 writer put there — and
/// that is [`sim_core::ChemistryParams::aging`]'s own presence tag, because `aging` is the
/// very next field of the enclosing struct. So:
///
/// * **`[aging]` present** writes `1`. The reader takes it as "there is a width table" and
///   tries to read a `Vec<f64>` length out of the first eight bytes of the aging section,
///   which is a `f64` and therefore an absurd count. Loud.
/// * **`[aging]` absent** writes `0`. The reader takes it as "no width table" and moves on,
///   having consumed a byte that belonged to the field after it — so every remaining field
///   of the chemistry has slid by one. Quiet, in the v16 sense.
///
/// Of the two shipped files that declare `[hysteresis]`, `na_ion_18650_generic` is the first
/// case and `nimh_subc_3ah_generic` the second, which is why neither direction is a
/// hypothetical.
///
/// **This is the field, not a snapshot**, on the same terms as its siblings above: there is
/// no non-guessing way to locate the chemistry's offset inside a blob, so no wider claim is
/// made here or in the version note.
#[test]
fn a_v19_shaped_hysteresis_section_does_not_parse_at_v20() {
    // The tail of a v19 chemistry from `hysteresis` onward, in declaration order:
    // `scale_v`, `gamma`, then `aging`, then `safety`. Everything after `gamma` belongs to
    // the enclosing struct and is exactly what makes this test interesting.
    let v19 = |aging: Option<sim_core::AgingParams>| {
        bincode::serialize(&(
            0.010_f64,
            25.0_f64,
            aging,
            None::<sim_core::chem::SafetyParams>,
        ))
        .expect("a v19-shaped chemistry tail serializes")
    };
    // What the reader expects at v20: the same tail with one more `Option` at the front of
    // it. Note there is no `safety` here — the reader has one field fewer to find because
    // the extra tag ate one.
    type V20Tail = (sim_core::HysteresisParams, Option<sim_core::AgingParams>);

    // --- the loud case: a chemistry that ages.
    let aging = sim_core::AgingParams {
        cal_pre_exp: 1.0e4,
        cal_ea_j_per_mol: 5.0e4,
        cal_soc_stress: vec![1.0, 1.0, 1.4],
        cyc_fade_per_ah: 2.0e-5,
        cyc_dod_stress_exp: 1.1,
        r_growth_per_capacity_loss: 1.5,
    };
    let parsed: Result<V20Tail, _> = bincode::deserialize(&v19(Some(aging)));
    assert!(
        parsed.is_err(),
        "a v19 hysteresis section followed by an [aging] section must fail at v20: the \
         aging tag is read as 'there is a width table' and the table's length prefix comes \
         out of a f64"
    );

    // --- the quiet case: a chemistry with no [aging], which is the NiMH file. The parse
    // succeeds, reports no width table, and has silently eaten the tag belonging to the
    // field after it.
    let quiet: V20Tail = bincode::deserialize(&v19(None)).expect(
        "with no [aging] the stale tail parses — if this ever errors, the value-dependence \
         documented above and in the v20 SNAPSHOT_VERSION note has gone away and both \
         should be corrected rather than quietly left",
    );
    assert!(
        quiet.0.width_over_soc.is_none(),
        "the aging tag has been read as an absent width table"
    );
    assert_eq!(quiet.0.scale_v, 0.010, "the two old fields are unmoved");
    assert_eq!(quiet.0.gamma, 25.0);
    assert!(
        quiet.1.is_none(),
        "and `aging` has been filled from `safety`'s tag, which is the slide that makes \
         this the v16 hazard rather than a harmless default"
    );

    // The positive control, so the failure above is a layout change rather than a broken
    // fixture: the same two numbers plus an explicit absent table are a v20 section.
    let v20 = bincode::serialize(&(0.010_f64, 25.0_f64, None::<sim_core::HysteresisWidth>))
        .expect("a v20-shaped hysteresis section serializes");
    let params: sim_core::HysteresisParams =
        bincode::deserialize(&v20).expect("that is exactly a v20 HysteresisParams");
    assert_eq!(params.scale_v, 0.010);
    assert!(params.width_over_soc.is_none());
}

/// A v20-shaped chemistry tail at v21: **quiet, and value-independent** — the first bump
/// in this file whose stale-blob hazard does not depend on a byte's value at all.
///
/// The sibling of [`the_version_field_is_what_rejects_a_v20_snapshot`], which answers the
/// case where the chemistry has no `[charge_acceptance]` and the bytes therefore do not
/// change. This is the other case: a v20 writer never wrote the new `Option`, so the tag
/// the v21 reader looks for immediately after `hysteresis` is
/// [`sim_core::ChemistryParams::aging`]'s own presence byte, exactly the position the v20
/// test above analyses. What differs is the payload. v20's new field was a table, so a
/// `1` sent the reader looking for a `Vec` length inside a `f64` and failed loudly; v21's
/// is a single bare `f64`, and **any eight bytes are a valid `f64`**. So:
///
/// * **`[aging]` present** writes `1`. The reader takes `cal_pre_exp` as the onset and
///   reads on, one field displaced. The section parses, into a number.
/// * **`[aging]` absent** writes `0`. The reader takes it as "no section", and every field
///   after it slides by one — the v20 quiet case again.
///
/// Neither direction errors inside the section itself. This is v16's hazard in its purest
/// form and is why the version check, not the parse, is what stands between a v20 blob and
/// a cell that claims a taper onset of ten thousand.
///
/// **This is the field, not a snapshot**, on the same terms as its siblings above: there is
/// no non-guessing way to locate the chemistry's offset inside a blob, so no wider claim is
/// made here or in the version note.
#[test]
fn a_v20_shaped_chemistry_tail_misparses_at_v21() {
    // The tail of a v20 chemistry from `hysteresis` onward, in declaration order:
    // `hysteresis`, `aging`, `safety`. No `charge_acceptance` — a v20 writer had none.
    let v20 = |aging: Option<sim_core::AgingParams>| {
        bincode::serialize(&(
            None::<sim_core::HysteresisParams>,
            aging,
            None::<sim_core::chem::SafetyParams>,
        ))
        .expect("a v20-shaped chemistry tail serializes")
    };
    // What the reader expects at v21: one more `Option` between the two. There is no
    // `safety` here — the reader has one field fewer to find because the extra tag ate one.
    type V21Tail = (
        Option<sim_core::HysteresisParams>,
        Option<sim_core::ChargeAcceptanceParams>,
        Option<sim_core::AgingParams>,
    );

    let aging = sim_core::AgingParams {
        cal_pre_exp: 1.0e4,
        cal_ea_j_per_mol: 5.0e4,
        cal_soc_stress: vec![1.0, 1.0, 1.4],
        cyc_fade_per_ah: 2.0e-5,
        cyc_dod_stress_exp: 1.1,
        r_growth_per_capacity_loss: 1.5,
    };
    // --- a chemistry that ages: the tag is `1` and the payload is whatever came next.
    let parsed: Result<V21Tail, _> = bincode::deserialize(&v20(Some(aging)));
    match parsed {
        Ok((hyst, Some(ca), _)) => {
            assert!(hyst.is_none());
            assert_eq!(
                ca.soc_onset, 1.0e4,
                "the stale aging section's first f64 has been read as the taper onset — \
                 the parse is quiet and the number is nonsense, which is the hazard"
            );
        }
        Ok((_, None, _)) => panic!(
            "an [aging] section's presence tag was read as an absent taper; the v21 note \
             says the opposite and one of them must be corrected"
        ),
        Err(e) => panic!(
            "the v21 note claims the section itself parses quietly out of an aging \
             section and it did not: {e}. Correct the note rather than this test"
        ),
    }

    // --- a chemistry with no [aging], which is the NiMH file: the section reads as absent
    // and the slide begins one field later.
    let quiet: V21Tail = bincode::deserialize(&v20(None)).expect(
        "with no [aging] the stale tail parses — if this ever errors, the value-independence \
         documented above and in the v21 SNAPSHOT_VERSION note has gone away and both \
         should be corrected rather than quietly left",
    );
    assert!(
        quiet.1.is_none(),
        "the aging tag has been read as an absent taper"
    );
    assert!(
        quiet.2.is_none(),
        "and `aging` has been filled from `safety`'s tag, which is the slide that makes \
         this the v16 hazard rather than a harmless default"
    );

    // The positive control, so the readings above are a layout change rather than a broken
    // fixture: an explicit section round-trips to itself.
    let v21 = bincode::serialize(&Some(sim_core::ChargeAcceptanceParams { soc_onset: 0.9 }))
        .expect("a v21-shaped section serializes");
    let params: Option<sim_core::ChargeAcceptanceParams> =
        bincode::deserialize(&v21).expect("that is exactly a v21 section");
    assert_eq!(
        params,
        Some(sim_core::ChargeAcceptanceParams { soc_onset: 0.9 })
    );
}

/// A v21 single-particle cell state does not fail to parse at v22 — it parses the two
/// numbers after it into the two new fields.
///
/// `bincode` writes the boxed `SpmState` inline and positionally, and in a `Cell` it is
/// followed by `capacity_factor` and `r0_factor`. So the v21 bytes `c_neg, c_pos, temp_k,
/// i_last` plus those two factors are exactly as long as a v22 state, and the reader fills
/// `soc_deficit` and `i_reversal_last` from them. On a scatter-free cell both factors are
/// `1.0`, which reads as a cell carrying its whole capacity past empty.
///
/// **The field, not a snapshot**, on its siblings' terms: what is shown is the mechanism,
/// which is what makes the version check the only thing between a v21 blob and that cell.
#[test]
fn a_v21_shaped_spm_state_misparses_at_v22() {
    let c_neg = vec![10_000.0_f64; 3];
    let c_pos = vec![30_000.0_f64; 3];
    // A v21 state (`c_neg`, `c_pos`, `temp_k`, `i_last`), then the cell's next two fields.
    let v21_then_cell = bincode::serialize(&(
        c_neg.clone(),
        c_pos.clone(),
        298.15_f64,
        2.5_f64,
        1.0_f64, // capacity_factor
        1.0_f64, // r0_factor
        // Today's reader closes the state on v26's `film_thickness_m`, which postdates this
        // test's question: a `None` tag, so what is read here is the v22 reader's answer.
        0_u8,
        // And on v31's four outlet fields, which postdate it too.
        0.0_f64,
        0.0_f64,
        0.0_f64,
        0.0_f64,
    ))
    .expect("a v21-shaped state and the cell fields after it serialize");
    let read: sim_core::SpmState = bincode::deserialize(&v21_then_cell).expect(
        "the v22 note says a v21 state parses quietly at v22 and it did not — correct the note \
         rather than this test",
    );
    assert_eq!(read.c_neg, c_neg);
    assert_eq!(read.i_last, 2.5);
    assert_eq!(
        read.soc_deficit, 1.0,
        "the cell's capacity factor has been read as its deficit — quiet, and nonsense, \
         which is the hazard the version check stands in front of"
    );
    assert_eq!(read.i_reversal_last, 1.0);

    // The positive control: a v22 state round-trips to itself, so the reading above is the
    // layout change and not a broken fixture.
    let v22 = sim_core::SpmState {
        c_neg,
        c_pos,
        temp_k: 298.15,
        i_last: 2.5,
        soc_deficit: 0.25,
        i_reversal_last: 0.5,
        film_thickness_m: None,
        metal_mol: 0.0,
        oxidised_mol: 0.0,
        i_deposit_last: 0.0,
        i_oxidise_last: 0.0,
    };
    let bytes = bincode::serialize(&v22).expect("a v22 state serializes");
    let back: sim_core::SpmState = bincode::deserialize(&bytes).expect("that is a v22 state");
    assert_eq!(back, v22);
}

/// A v22 `Dfn` state does not fail to parse at v23 — the `f64` after it becomes its deficit.
///
/// The state closes on `tangent: Option<(f64, f64)>`; in a `Cell` it is followed by
/// `capacity_factor`. Read at v23 the reader takes that factor as `soc_deficit`, so a
/// scatter-free cell comes back carrying its whole capacity past empty. The field, not a
/// snapshot, on its siblings' terms.
#[test]
fn a_v22_shaped_dfn_state_misparses_at_v23() {
    let c_e = vec![1000.0_f64; 3];
    let c_neg = vec![vec![10_000.0_f64; 2]; 2];
    let c_pos = vec![vec![30_000.0_f64; 2]; 2];
    let u = vec![0.5_f64; 4];
    let tangent = Some((3.7_f64, 0.02_f64));
    let v22_then_cell = bincode::serialize(&(
        c_e.clone(),
        c_neg.clone(),
        c_pos.clone(),
        u.clone(),
        298.15_f64,
        2.5_f64,
        tangent,
        1.0_f64, // capacity_factor
        // Today's reader closes the state on v27's `film_thickness_m`, v29's `plating` and
        // v33's two fields, which postdate this test's question: two `None` tags, an empty
        // list and a zero, so what is read here is the v23 reader's answer.
        0_u8,
        0_u8,
        0_u64,
        0.0_f64,
    ))
    .expect("a v22-shaped state and the cell field after it serialize");
    let read: sim_core::DfnState = bincode::deserialize(&v22_then_cell).expect(
        "the v23 note says a v22 state parses quietly at v23 and it did not — correct the note \
         rather than this test",
    );
    assert_eq!(read.c_e, c_e);
    assert_eq!(read.tangent, tangent);
    assert_eq!(
        read.soc_deficit, 1.0,
        "the cell's capacity factor has been read as its deficit — the hazard the version \
         check stands in front of"
    );
}

/// A v23 `BmsConfig` is a variant tag short at v24, and whether that fails depends on the
/// value that follows it in the snapshot.
///
/// In a `Bms` the config is followed by the estimate, an `f64`. bincode writes an enum's
/// variant as a `u32`, so the v24 reader takes the estimate's low four bytes as the
/// estimator: for 0.6 those are `0x3333_3333`, an unknown variant, and the read fails; for
/// exactly 0.5 they are zero, which is `CoulombCount`, and the read goes on four bytes out
/// of step. Loud or quiet by the state of charge the pack was saved at — which is why the
/// version field is what has to refuse a v23 blob, and why the pair test above cannot
/// stand for a pack with a BMS. The field, not a snapshot, on its siblings' terms.
#[test]
fn a_v23_shaped_bms_config_parses_or_not_by_its_next_value() {
    use sim_core::{BmsConfig, EstimatorConfig};
    // A v23 `BmsConfig`: every field up to `min_ocv_slope_v_per_soc`, in order. `None`
    // for the two optional policies, then the scalars and the probe list.
    let v23_then = |next: f64| {
        bincode::serialize(&(
            None::<()>,
            None::<()>,
            0.02_f64,
            0.01_f64,
            vec![(0_u16, 0_u16)],
            0.03_f64,
            0.05_f64,
            600.0_f64,
            0.1_f64,
            0.15_f64,
            next, // the `Bms`'s estimate, which follows its config
        ))
        .expect("a v23-shaped config serializes")
    };
    assert!(
        bincode::deserialize::<BmsConfig>(&v23_then(0.6)).is_err(),
        "the v24 note says an estimate of 0.6 makes a v23 config fail loudly, and it parsed"
    );
    let quiet: BmsConfig = bincode::deserialize(&v23_then(0.5)).expect(
        "the v24 note says an estimate of 0.5 makes a v23 config parse quietly, and it did          not — correct the note rather than this test",
    );
    assert_eq!(quiet.estimator, EstimatorConfig::CoulombCount);
    assert_eq!(quiet.min_ocv_slope_v_per_soc, 0.15);
}

/// A v24 `[spm]` section fails to parse at v25 — by one of two routes, chosen by the first
/// byte of the positive particle's radius.
///
/// v25 appends `regular_solution: Option<RegularSolutionParams>` to each electrode. bincode
/// writes an `Option` as a one-byte tag and writes fields positionally, so a v24 section
/// read at v25 takes the first byte of the **positive** electrode's radius as the negative
/// electrode's tag. For the shipped LG M50 radius, 5.22e-6, that byte is `0xf7`, not a tag,
/// and the read fails there. For a radius whose low byte is `0x00` it reads as `None`, the
/// positive electrode is read one byte out of step, and the read fails at its potential
/// table: the length prefix, read a byte late, carries the real length's low byte in its top
/// byte (`2 << 56` entries here). **Written expecting that second route to parse quietly;
/// measured, it does not**, so this says what was measured. A quiet parse would need a table
/// whose length is a multiple of 256. The version field refuses a v24 blob before either.
/// The field, not a snapshot, on its siblings' terms.
#[test]
fn a_v24_shaped_spm_section_fails_by_its_radius_or_its_table_length() {
    use sim_core::chem::{ElectrodeParams, OcpTable, SpmParams};
    let electrode = |r: f64| ElectrodeParams {
        particle_radius_m: r,
        diffusivity_m2_per_s: 4.0e-15,
        c_max_mol_per_m3: 63104.0,
        active_volume_fraction: 0.665,
        thickness_m: 7.56e-5,
        m_ref: 3.42e-6,
        reaction_ea_j_per_mol: 17800.0,
        diffusivity_ea_j_per_mol: 0.0,
        charge_transfer_alpha: 0.5,
        stoich_min: 0.26,
        stoich_max: 0.85,
        docp_dt_v_per_k: 0.0,
        ocp: OcpTable {
            stoich: vec![0.2, 0.9],
            volts: vec![4.4, 3.5],
        },
        regular_solution: None,
        entropic: None,
    };
    let spm = |r_pos: f64| SpmParams {
        t_ref_k: 298.15,
        c_e_mol_per_m3: 1000.0,
        electrode_area_m2: 0.1027,
        contact_resistance_ohm: 0.0,
        negative: electrode(5.86e-6),
        positive: electrode(r_pos),
        sei: None,
        overcharge: sim_core::OverchargeParams {
            oxidation_onset_v: 4.57,
            oxidation_exchange_a_per_m2: 3.94e-2,
            oxidation_transfer_coefficient: 0.5,
            deposition_rate_constant_m_per_s: 4.8e-11,
            deposition_transfer_coefficient: 0.65,
        },
    };
    // A v24 writer's bytes: each electrode's v25 bytes without the new field's tag, which a
    // `None` writes as one zero byte at the electrode's end. Then the `f64` that follows.
    let v24_then = |p: &SpmParams| {
        let mut out = bincode::serialize(&(
            p.t_ref_k,
            p.c_e_mol_per_m3,
            p.electrode_area_m2,
            p.contact_resistance_ohm,
        ))
        .expect("the scalars serialize");
        for e in [&p.negative, &p.positive] {
            let b = bincode::serialize(e).expect("an electrode serializes");
            assert_eq!(b.last(), Some(&0), "a `None` tag closes the v25 electrode");
            out.extend_from_slice(&b[..b.len() - 1]);
        }
        out.extend(bincode::serialize(&298.15_f64).expect("an f64 serializes"));
        out
    };
    assert!(
        bincode::deserialize::<SpmParams>(&v24_then(&spm(5.22e-6))).is_err(),
        "the v25 note says the shipped radius makes a v24 section fail loudly, and it parsed"
    );
    let zero_low_byte = f64::from_bits(5.22e-6_f64.to_bits() & !0xff);
    assert!(
        bincode::deserialize::<SpmParams>(&v24_then(&spm(zero_low_byte))).is_err(),
        "the v25 note says a radius with a zero low byte reads the tag as `None` and then \
         fails on the potential table's length, and it parsed"
    );

    // The positive control: a v25 section round-trips to itself.
    let v25 = spm(5.22e-6);
    let bytes = bincode::serialize(&v25).expect("a v25 section serializes");
    let back: SpmParams = bincode::deserialize(&bytes).expect("that is a v25 section");
    assert_eq!(back, v25);
}

/// A v25 single-particle cell state at v26 reads the next byte as its film's tag — and what
/// that byte is decides whether it fails.
///
/// v26 closes `SpmState` on `film_thickness_m: Option<f64>`. In a `Cell` the state is
/// followed by `capacity_factor`, so a v26 reader takes that factor's **low byte** as the
/// tag. A scatter-free cell's factor is `1.0`, whose low byte is zero: the tag reads `None`
/// and the cell parses quietly, one byte out of step with everything after it. A scattered
/// factor's low byte is almost never 0 or 1, and bincode refuses any other tag. The field,
/// not a snapshot, on its siblings' terms.
#[test]
fn a_v25_shaped_spm_state_reads_its_capacity_factor_as_a_film_tag() {
    let state = sim_core::SpmState {
        c_neg: vec![10_000.0; 3],
        c_pos: vec![30_000.0; 3],
        temp_k: 298.15,
        i_last: 2.5,
        soc_deficit: 0.0,
        i_reversal_last: 0.0,
        film_thickness_m: None,
        metal_mol: 0.0,
        oxidised_mol: 0.0,
        i_deposit_last: 0.0,
        i_oxidise_last: 0.0,
    };
    let v25_then = |factor: f64| {
        let mut b = bincode::serialize(&state).expect("a state serializes");
        // Since v31 the state closes on four `f64`s after the film's tag; a v25 writer wrote
        // none of them, and the cell's fields after it supply today's reader with them.
        b.truncate(b.len() - 4 * 8);
        assert_eq!(b.pop(), Some(0), "a `None` tag closes the v26 state");
        b.extend(
            bincode::serialize(&(factor, 1.0_f64, 1.0_f64, 1.0_f64, 0.0_f64))
                .expect("the cell's factors and its health's first fields"),
        );
        b
    };
    let quiet: sim_core::SpmState = bincode::deserialize(&v25_then(1.0))
        .expect("a scatter-free cell's factor has a zero low byte, so the v26 note says it parses");
    assert_eq!(quiet.film_thickness_m, None);
    assert_eq!(quiet.c_neg, state.c_neg);
    let scattered = 0.97_f64;
    assert!(
        !matches!(scattered.to_bits() & 0xff, 0 | 1),
        "the fixture needs a factor whose low byte is not a valid tag"
    );
    assert!(
        bincode::deserialize::<sim_core::SpmState>(&v25_then(scattered)).is_err(),
        "a scattered factor's low byte is not a tag, so the v26 note says this fails"
    );
}

/// A v26 `Dfn` cell state at v27 reads the next byte as its film's tag — and what that byte
/// is decides whether it fails.
///
/// v27 closes `DfnState` on `film_thickness_m: Option<Vec<f64>>`. In a `Cell` the state is
/// followed by `capacity_factor`, so a v27 reader takes that factor's **low byte** as the
/// tag, exactly as v26 did to an `Spm` cell: a scatter-free cell's `1.0` reads `None` and
/// parses quietly, one byte out of step; a scattered factor's low byte is almost never 0 or
/// 1, and bincode refuses any other tag. The field, not a snapshot, on its siblings' terms.
///
/// Since v33 the scatter-free one fails too, two fields on: past the two tags the rest of the
/// factor is read as the metal store's length, and no list is that long.
#[test]
fn a_v26_shaped_dfn_state_reads_its_capacity_factor_as_a_film_tag() {
    let state = sim_core::DfnState {
        c_e: vec![1000.0; 3],
        c_neg: vec![vec![10_000.0; 2]; 2],
        c_pos: vec![vec![30_000.0; 2]; 2],
        u: vec![0.5; 4],
        temp_k: 298.15,
        i_last: 2.5,
        tangent: Some((3.7, 0.02)),
        soc_deficit: 0.0,
        film_thickness_m: None,
        plating: None,
        metal_mol_m2: Vec::new(),
        oxidised_mol: 0.0,
    };
    let v26_then = |factor: f64| {
        let mut b = bincode::serialize(&state).expect("a state serializes");
        // Since v33 an empty metal store's length and the oxidised counter close it.
        b.truncate(b.len() - 16);
        // Since v29 a second `None`, the plating store's, follows the film's; a v26 state
        // had neither. A factor of 1.0's low two bytes are both zero, so both read `None`.
        assert_eq!(b.pop(), Some(0), "a `None` tag closes the v29 state");
        assert_eq!(b.pop(), Some(0), "and the film's `None` precedes it");
        b.extend(bincode::serialize(&(factor, 1.0_f64)).expect("the cell's factors"));
        b
    };
    assert!(
        bincode::deserialize::<sim_core::DfnState>(&v26_then(1.0)).is_err(),
        "since v33 the factor's own bytes are read as the metal store's length"
    );
    let scattered = 0.97_f64;
    assert!(
        !matches!(scattered.to_bits() & 0xff, 0 | 1),
        "the fixture needs a factor whose low byte is not a valid tag"
    );
    assert!(
        bincode::deserialize::<sim_core::DfnState>(&v26_then(scattered)).is_err(),
        "a scattered factor's low byte is not a tag, so the v27 note says this fails"
    );

    // The positive control: a filmed v27 state round-trips to itself.
    let filmed = sim_core::DfnState {
        film_thickness_m: Some(vec![5.0e-9, 6.0e-9]),
        ..state.clone()
    };
    let bytes = bincode::serialize(&filmed).expect("a v27 state serializes");
    let back: sim_core::DfnState = bincode::deserialize(&bytes).expect("that is a v27 state");
    assert_eq!(back, filmed);
}

/// A v25 aging config at v26 reads the sub-clock's accumulator as its calendar selector.
///
/// v26 appends `calendar`, a unit enum bincode writes as a `u32` variant index, after
/// `sub_clock_period_s`. In `Aging` the config is followed by the accumulated time, an `f64`,
/// so a v26 reader takes its low four bytes as the variant. An accumulator of `0.0` — every
/// pack snapshot on a tick — or any round number reads as variant 0, the drawn curve, and the
/// pack parses on four bytes out of step; `0.1 s` reads as an unknown variant and fails.
///
/// Since v29 the config closes on the plating selector too, so the accumulator's *high* four
/// bytes are read as that variant: `0.0`'s are zero (the threshold) and the read still
/// parses; a round `3.0`'s are `0x40080000`, no variant, and it now fails there.
#[test]
fn a_v25_shaped_aging_config_reads_its_accumulator_as_the_calendar() {
    let v25_then = |accum_s: f64| {
        bincode::serialize(&(10.0_f64, accum_s, 7.0_f64)).expect("a v25 config and accumulator")
    };
    assert!(
        bincode::deserialize::<sim_core::AgingConfig>(&v25_then(3.0)).is_err(),
        "since v29, 3.0's high half is read as the plating selector and is no variant"
    );
    let read: sim_core::AgingConfig = bincode::deserialize(&v25_then(0.0))
        .expect("an accumulator with zero low bytes reads as variant 0");
    assert_eq!(read.calendar, sim_core::CalendarModel::Curve);
    assert!(
        bincode::deserialize::<sim_core::AgingConfig>(&v25_then(0.1)).is_err(),
        "0.1's low four bytes are no variant, so the v26 note says this fails"
    );
}

/// A v25 `[spm]` section at v26 reads the chemistry's next byte — the `[dfn]` section's tag —
/// as its film's.
///
/// v26 appends `sei: Option<SeiParams>` to `SpmParams`, which a chemistry follows with
/// `dfn: Option<DfnParams>`. On the shipped LG M50 that is `Some`: the tag reads as a film and
/// the electrolyte section's next fifty-six bytes become its seven constants, quietly. A
/// chemistry with no `[dfn]` reads `None` and goes on one byte short. Either way the field
/// parses; only what comes after it, or the version check, can refuse the blob.
#[test]
fn a_v25_shaped_spm_section_reads_the_dfn_tag_as_a_film() {
    let section = || sim_core::SpmParams {
        t_ref_k: 298.15,
        c_e_mol_per_m3: 1000.0,
        electrode_area_m2: 0.1027,
        contact_resistance_ohm: 0.0,
        negative: electrode(),
        positive: electrode(),
        sei: None,
        overcharge: sim_core::OverchargeParams {
            oxidation_onset_v: 4.57,
            oxidation_exchange_a_per_m2: 3.94e-2,
            oxidation_transfer_coefficient: 0.5,
            deposition_rate_constant_m_per_s: 4.8e-11,
            deposition_transfer_coefficient: 0.65,
        },
    };
    let v25 = {
        let mut b = bincode::serialize(&section()).expect("a section serializes");
        // Since v31 the section closes on `[spm.overcharge]`'s five numbers after the film's
        // tag; a v25 writer wrote neither.
        b.truncate(b.len() - 5 * 8);
        assert_eq!(b.pop(), Some(0), "a `None` tag closes the v26 section");
        b
    };
    // What follows the film at v31: five numbers, which a v25 blob supplies from whatever its
    // chemistry goes on with. They do not decide anything below.
    let tail =
        bincode::serialize(&(1.0_f64, 2.0_f64, 3.0_f64, 4.0_f64, 5.0_f64)).expect("five numbers");
    let mut with_dfn = v25.clone();
    with_dfn.push(1);
    with_dfn.extend(
        bincode::serialize(&(
            0.25_f64, 0.335_f64, 0.47_f64, 1.5_f64, 1.5_f64, 215.0_f64, 0.18_f64,
        ))
        .expect("seven numbers"),
    );
    with_dfn.extend(&tail);
    let read: sim_core::SpmParams =
        bincode::deserialize(&with_dfn).expect("any seven numbers are a film's constants");
    let film = read.sei.expect("the [dfn] tag became a film");
    assert_eq!(
        film.d_li_m2_per_s, 0.25,
        "the electrolyte's first number became D_li"
    );
    let mut without = v25;
    without.push(0);
    without.extend(&tail);
    let read: sim_core::SpmParams =
        bincode::deserialize(&without).expect("a `None` [dfn] tag reads as no film");
    assert_eq!(read.sei, None);
}

/// A v28 `AgingConfig` at v29 reads the first four bytes after it — the pack's aging
/// accumulator's low half — as its plating selector.
///
/// v29 appends `plating: PlatingModel`, a unit enum `bincode` writes as a `u32` variant, after
/// `calendar`. An accumulator of `0.0` (every pack on a tick) or any round number — whose low
/// half is zero — reads as variant 0, the threshold, and the pack parses on four bytes out of
/// step; `0.1 s`'s low half is no variant and the read fails there.
#[test]
fn a_v28_shaped_aging_config_reads_its_accumulator_as_the_plating_model() {
    let v28_then = |accum_s: f64| {
        let mut b = bincode::serialize(&10.0_f64).expect("the period");
        b.extend(0_u32.to_le_bytes()); // the calendar: Curve
        b.extend(bincode::serialize(&(accum_s, 7.0_f64)).expect("the accumulator"));
        b
    };
    for accum in [0.0, 3.0] {
        let read: sim_core::AgingConfig = bincode::deserialize(&v28_then(accum))
            .expect("an accumulator with a zero low half reads as variant 0");
        assert_eq!(
            read.plating,
            sim_core::PlatingModel::Threshold,
            "accum {accum}"
        );
    }
    assert!(
        bincode::deserialize::<sim_core::AgingConfig>(&v28_then(0.1)).is_err(),
        "0.1's low four bytes are no plating variant, so the v29 note says this fails"
    );
}

/// A v28 `Dfn` state at v29 reads the byte after it — the cell's `capacity_factor`'s low byte
/// — as its plating store's tag.
///
/// v29 appends `plating: Option<PlatedLithium>` after `film_thickness_m`. As at v27 the cell's
/// factor follows the state: a scatter-free `1.0` has a zero low byte and reads as `None`,
/// quietly at v29 — and since v33 fails at the metal store's length, which the factor's other
/// seven bytes begin; a scattered factor's is no tag and the read fails at the field.
#[test]
fn a_v28_shaped_dfn_state_reads_its_capacity_factor_as_a_plating_tag() {
    let state = sim_core::DfnState {
        c_e: vec![1000.0; 3],
        c_neg: vec![vec![10_000.0; 2]; 2],
        c_pos: vec![vec![30_000.0; 2]; 2],
        u: vec![0.5; 4],
        temp_k: 298.15,
        i_last: 2.5,
        tangent: Some((3.7, 0.02)),
        soc_deficit: 0.0,
        film_thickness_m: None,
        plating: None,
        metal_mol_m2: Vec::new(),
        oxidised_mol: 0.0,
    };
    let v28_then = |factor: f64| {
        let mut b = bincode::serialize(&state).expect("a state serializes");
        b.truncate(b.len() - 16); // v33's two fields, the store empty
        assert_eq!(b.pop(), Some(0), "a `None` tag closes the v29 state");
        b.extend(bincode::serialize(&(factor, 1.0_f64)).expect("the cell's factors"));
        b
    };
    assert!(
        bincode::deserialize::<sim_core::DfnState>(&v28_then(1.0)).is_err(),
        "since v33 the factor's other bytes are read as the metal store's length"
    );
    assert!(
        bincode::deserialize::<sim_core::DfnState>(&v28_then(0.97)).is_err(),
        "a scattered factor's low byte is not a tag"
    );

    // The positive control: a plating v29 state round-trips to itself.
    let plating = sim_core::DfnState {
        plating: Some(sim_core::PlatedLithium {
            reversible_mol_m2: vec![1.0e-6, 2.0e-6],
            dead_mol_m2: vec![3.0e-6, 4.0e-6],
        }),
        ..state.clone()
    };
    let bytes = bincode::serialize(&plating).expect("a v29 state serializes");
    let back: sim_core::DfnState = bincode::deserialize(&bytes).expect("that is a v29 state");
    assert_eq!(back, plating);
}

/// A v29 `[dfn.plating]` at v30 reads the eight bytes after it — the chemistry's `[safety]`
/// tag and the first seven bytes of its onset temperature — as its short hazard, and the
/// onset's top byte as the next tag, where the read fails.
///
/// v30 appends `short_hazard_per_dead_ah` after `dead_share`, and `[dfn]` is the last section
/// before `[safety]` in a chemistry. The only shipped chemistry with `[dfn.plating]` (the LG
/// M50) has a `[safety]`, whose onset, 443.15 K, has a top byte of `0x40`: no `Option` tag.
#[test]
fn a_v29_shaped_plating_section_reads_the_safety_tag_into_its_hazard() {
    let mut v29_then_safety =
        bincode::serialize(&(4.8e-11_f64, 0.65_f64, 0.5_f64)).expect("three numbers");
    v29_then_safety.push(1); // `Some(SafetyParams)`
    v29_then_safety.extend(443.15_f64.to_le_bytes()); // its onset
    let read: sim_core::PlatingParams =
        bincode::deserialize(&v29_then_safety).expect("any eight bytes are a hazard");
    assert_eq!(read.dead_share, 0.5);
    let mut eight = [1_u8; 8];
    eight[1..].copy_from_slice(&443.15_f64.to_le_bytes()[..7]);
    assert_eq!(
        read.short_hazard_per_dead_ah.to_bits(),
        f64::from_le_bytes(eight).to_bits()
    );
    let next = &v29_then_safety[32..];
    assert!(
        bincode::deserialize::<Option<u8>>(next).is_err(),
        "the onset's top byte, 0x{:02x}, is no Option tag",
        next[0]
    );

    // The positive control: a v30 section round-trips to itself.
    let v30 = sim_core::PlatingParams {
        rate_constant_m_per_s: 4.8e-11,
        transfer_coefficient: 0.65,
        dead_share: 0.5,
        short_hazard_per_dead_ah: 0.7,
    };
    let bytes = bincode::serialize(&v30).expect("a v30 section serializes");
    let back: sim_core::PlatingParams = bincode::deserialize(&bytes).expect("a v30 section");
    assert_eq!(back, v30);
}

fn electrode() -> sim_core::ElectrodeParams {
    sim_core::ElectrodeParams {
        particle_radius_m: 5.22e-6,
        diffusivity_m2_per_s: 4.0e-15,
        c_max_mol_per_m3: 63104.0,
        active_volume_fraction: 0.665,
        thickness_m: 7.56e-5,
        m_ref: 3.42e-6,
        reaction_ea_j_per_mol: 17800.0,
        diffusivity_ea_j_per_mol: 0.0,
        charge_transfer_alpha: 0.5,
        stoich_min: 0.26,
        stoich_max: 0.85,
        docp_dt_v_per_k: 0.0,
        ocp: sim_core::OcpTable {
            stoich: vec![0.2, 0.9],
            volts: vec![4.4, 3.5],
        },
        regular_solution: None,
        entropic: None,
    }
}

/// A v30 single-particle state at v31 does not fail to parse — the cell's next four numbers
/// become its metal, its oxidised counter and its two outlet shares.
///
/// v31 closes `SpmState` on four `f64`s after `film_thickness_m` (Phase 13 slice A). In a
/// `Cell` the state is followed by `capacity_factor`, `r0_factor` and the health's
/// `soh_capacity` and `soh_resistance`, all `1.0` on a fresh scatter-free cell. So a v31 reader
/// brings that cell back holding **a mole of deposited lithium** — 26.8 A·h, five times the
/// LG M50's capacity — and depositing and oxidising an ampere each, quietly. Any eight bytes
/// are an `f64`. The field, not a snapshot, on its siblings' terms.
#[test]
fn a_v30_shaped_spm_state_reads_the_cells_factors_as_metal() {
    let v31 = sim_core::SpmState {
        c_neg: vec![10_000.0; 3],
        c_pos: vec![30_000.0; 3],
        temp_k: 298.15,
        i_last: 2.5,
        soc_deficit: 0.0,
        i_reversal_last: 0.0,
        film_thickness_m: None,
        metal_mol: 0.0,
        oxidised_mol: 0.0,
        i_deposit_last: 0.0,
        i_oxidise_last: 0.0,
    };
    let mut v30_then_cell = bincode::serialize(&v31).expect("a state serializes");
    v30_then_cell.truncate(v30_then_cell.len() - 4 * 8);
    v30_then_cell.extend(
        bincode::serialize(&(1.0_f64, 1.0_f64, 1.0_f64, 1.0_f64))
            .expect("the cell's two factors and its health's two multipliers"),
    );
    let read: sim_core::SpmState = bincode::deserialize(&v30_then_cell).expect(
        "a v30 state parses quietly at v31 by the note above; if it no longer does, correct the \
         note rather than this test",
    );
    assert_eq!(read.c_neg, v31.c_neg);
    assert_eq!(
        (
            read.metal_mol,
            read.oxidised_mol,
            read.i_deposit_last,
            read.i_oxidise_last
        ),
        (1.0, 1.0, 1.0, 1.0),
        "the cell's factors have been read as a mole of metal and two outlet currents"
    );
    // The positive control: a v31 state round-trips to itself.
    let bytes = bincode::serialize(&v31).expect("a v31 state serializes");
    let back: sim_core::SpmState = bincode::deserialize(&bytes).expect("that is a v31 state");
    assert_eq!(back, v31);
}

/// A v31 many-particle state at v32 does what
/// [`a_v30_shaped_spm_state_reads_the_cells_factors_as_metal`] measures on the single-particle
/// one a version earlier: the cell's next four numbers — its two factors and its health's two
/// multipliers, all `1.0` on a fresh cell — become its metal, its oxidised counter and its two
/// outlet shares, quietly.
#[test]
fn a_v31_shaped_ensemble_state_reads_the_cells_factors_as_metal() {
    let v32 = sim_core::EnsembleState {
        c_neg: vec![10_000.0; 3],
        c_pos: vec![20_000.0; 6],
        radii_m: vec![5.0e-8; 2],
        i_particles_last: vec![1.25; 2],
        temp_k: 298.15,
        i_last: 2.5,
        soc_deficit: 0.0,
        i_reversal_last: 0.0,
        metal_mol: 0.0,
        oxidised_mol: 0.0,
        i_deposit_last: 0.0,
        i_oxidise_last: 0.0,
    };
    let bytes = bincode::serialize(&v32).expect("a state serializes");
    let mut v31_then_cell = bytes[..bytes.len() - 4 * 8].to_vec();
    v31_then_cell.extend(bincode::serialize(&(1.0_f64, 1.0_f64, 1.0_f64, 1.0_f64)).unwrap());
    let read: sim_core::EnsembleState = bincode::deserialize(&v31_then_cell).expect(
        "a v31 state parses quietly at v32 by the note above; if it no longer does, correct the \
         note rather than this test",
    );
    assert_eq!(read.c_pos, v32.c_pos);
    assert_eq!(
        (
            read.metal_mol,
            read.oxidised_mol,
            read.i_deposit_last,
            read.i_oxidise_last
        ),
        (1.0, 1.0, 1.0, 1.0)
    );
    // The positive control: a v32 state round-trips to itself.
    let back: sim_core::EnsembleState = bincode::deserialize(&bytes).expect("a v32 state");
    assert_eq!(back, v32);
}

/// A v32 `Dfn` state at v33 fails at the field that moved: v33 appends `metal_mol_m2`, a list,
/// and `oxidised_mol` after `plating`, and in a `Cell` the state is followed by its
/// `capacity_factor`, so a v33 reader takes that factor's eight bytes as the list's length. Any
/// factor near one is above 4e18 read that way, and the read runs out of bytes. Unlike the other
/// two porous models' four plain numbers (v31, v32), no cell of any scatter parses quietly.
#[test]
fn a_v32_shaped_dfn_state_fails_at_its_metal() {
    let v33 = sim_core::DfnState {
        c_e: vec![1000.0; 3],
        c_neg: vec![vec![10_000.0; 2]; 2],
        c_pos: vec![vec![30_000.0; 2]; 2],
        u: vec![0.5; 4],
        temp_k: 298.15,
        i_last: 2.5,
        tangent: Some((3.7, 0.02)),
        soc_deficit: 0.0,
        film_thickness_m: None,
        plating: None,
        metal_mol_m2: vec![1.0e-3, 2.0e-3],
        oxidised_mol: 0.01,
    };
    let bytes = bincode::serialize(&v33).expect("a state serializes");
    for factor in [1.0_f64, 0.97, 1.03] {
        let mut v32_then_cell = bytes[..bytes.len() - (8 + 2 * 8 + 8)].to_vec();
        v32_then_cell.extend(bincode::serialize(&(factor, 1.0_f64, 1.0_f64, 1.0_f64)).unwrap());
        assert!(
            bincode::deserialize::<sim_core::DfnState>(&v32_then_cell).is_err(),
            "a factor of {factor} read as a metal store's length"
        );
    }
    // The positive control: a v33 state round-trips to itself.
    let back: sim_core::DfnState = bincode::deserialize(&bytes).expect("a v33 state");
    assert_eq!(back, v33);
}
