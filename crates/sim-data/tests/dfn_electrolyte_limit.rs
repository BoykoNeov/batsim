//! Where the Doyle–Fuller–Newman cell stops being able to answer, and the flag that says so
//! — `docs/plans/dfn-electrolyte-limit.md`, against the **shipped** LG M50.
//!
//! Driven at 3 C and above the positive electrode is pinched: its particles next to the
//! separator fill to their surface, while deeper in, beside particles with room, the
//! electrolyte has run out. Past that the model has no physical answer — the solve either
//! fails or converges on a particle surface past full, handed lithium it cannot hold.
//! [`EventFlags::SURFACE_OUT_OF_RANGE`] reports the second, and changes no number. The
//! `Spm` raises it on the same terms. Neither raises it on a charge past full, whose particles
//! stop at their edges (Phase 13), nor the `Spm` past empty, where that model parks a surface
//! on its clamp margin and rounding lands it a hair outside: the last three tests hold that.
//!
//! A solve that refuses the over-full answer was built and measured instead (the note): it
//! finds nothing past the limit, and loses the current's lithium from the cell's books.

use sim_core::{
    CellModelConfig, ChemistryParams, Demand, Env, EventFlags, Pack, PackConfig, Scatter,
    ThermalConfig,
};

const LGM50: &str = include_str!("../../../chemistries/nmc_21700_lgm50.toml");

/// The shipped cell's nameplate \[Ah\].
const Q_AH: f64 = 5.153198;

/// The chemistry's discharge cut-off \[V\].
const V_MIN: f64 = 2.5;

fn chem() -> ChemistryParams {
    sim_data::parse_chemistry(LGM50).expect("the shipped LG M50 parses")
}

fn env() -> Env {
    Env {
        t_ambient: 298.15,
        t_coolant: None,
    }
}

/// A 1S1P isothermal unprotected `Spm` at the recommended 20 shells.
fn spm_pack(soc: f64) -> Pack {
    let config = PackConfig {
        aging: None,
        bms: None,
        thermal: ThermalConfig::Isothermal,
        series: 1,
        parallel: 1,
        initial_soc: soc,
        initial_temp_k: 298.15,
        seed: 0,
        scatter: Scatter {
            capacity_sigma: 0.0,
            r0_sigma: 0.0,
        },
        cell_model: CellModelConfig::Spm { shells: 20 },
    };
    Pack::new(&config, chem()).expect("builds")
}

/// A 1S1P isothermal unprotected `Dfn` at 10/5/10 — `cc_discharge_3c_dfn.toml`'s pack, with
/// the shell count as a knob.
fn pack(soc: f64, shells: usize) -> Pack {
    let config = PackConfig {
        aging: None,
        bms: None,
        thermal: ThermalConfig::Isothermal,
        series: 1,
        parallel: 1,
        initial_soc: soc,
        initial_temp_k: 298.15,
        seed: 0,
        scatter: Scatter {
            capacity_sigma: 0.0,
            r0_sigma: 0.0,
        },
        cell_model: CellModelConfig::Dfn {
            shells,
            nodes_negative: 10,
            nodes_separator: 5,
            nodes_positive: 10,
        },
    };
    Pack::new(&config, chem()).expect("builds")
}

/// The 3 C scenario at its own 2 s step: the cut-off step is the first flagged, at the
/// voltage guided-path step `the-electrolyte-starves` quotes, and no step before it is.
///
/// That step **converged**: [`EventFlags::SOLVE_UNCONVERGED`] first arrives two steps later,
/// so before this flag nothing said the 2.42 V was read off a surface past full.
#[test]
fn the_3c_cut_off_step_is_the_first_one_flagged() {
    let mut p = pack(1.0, 20);
    let i = 3.0 * Q_AH;
    let mut t = 0.0;
    loop {
        t += 2.0;
        let tele = p.step(2.0, Demand::Current(i), &env());
        let flagged = tele.flags.contains(EventFlags::SURFACE_OUT_OF_RANGE);
        if t < 464.0 {
            assert!(
                !flagged,
                "flagged at {t} s, before the cut-off: V = {}",
                tele.v_terminal
            );
            assert!(tele.v_terminal > V_MIN, "crossed early, at {t} s");
            continue;
        }
        assert!(
            flagged,
            "the cut-off step must be flagged: {:?}",
            tele.flags
        );
        assert!(
            !tele.flags.contains(EventFlags::SOLVE_UNCONVERGED),
            "and it converged — which is why this flag is the only report"
        );
        assert!(tele.v_terminal < V_MIN, "464 s is the cut-off step");
        assert!(
            (tele.v_terminal - 2.421753).abs() < 5.0e-7,
            "the flag changes no number: V = {}",
            tele.v_terminal
        );
        break;
    }
    // And it stays up: the model does not come back from the pinch under the same current.
    for _ in 0..10 {
        let tele = p.step(2.0, Demand::Current(i), &env());
        assert!(tele.flags.contains(EventFlags::SURFACE_OUT_OF_RANGE));
    }
}

/// At 1 C the cell reaches its cut-off with its electrolyte intact and every surface inside
/// its range, and a minute past it the flag has still not been raised.
#[test]
fn a_1c_discharge_through_its_cut_off_never_raises_it() {
    let mut p = pack(1.0, 10);
    let mut cut = None;
    let mut t = 0.0;
    while cut.is_none_or(|c| t < c + 60.0) {
        t += 10.0;
        let tele = p.step(10.0, Demand::Current(Q_AH), &env());
        assert!(
            !tele.flags.contains(EventFlags::SURFACE_OUT_OF_RANGE),
            "flagged at {t} s at 1 C"
        );
        if cut.is_none() && tele.v_terminal < V_MIN {
            cut = Some(t);
        }
        assert!(t < 4000.0, "never reached the cut-off");
    }
}

/// The other end of the range raises it no longer: a charge driven on past the 4.2 V ceiling
/// stops each node's particles at their edges and sends the rest to the outlets (Phase 13
/// slice C, `docs/plans/phase-13-slice-c-dfn.md`). Before the slice the same two drives, from
/// half charge at 10 s steps, were flagged from 250 s at 3 C and from 2090 s at 1 C. The control
/// is the oxidation: a run that reached no outlet would prove nothing.
#[test]
fn a_charge_driven_on_past_full_is_not_flagged_since_its_particles_stop_at_their_edges() {
    for (c_rate, steps) in [(3.0, 100), (1.0, 300)] {
        let mut p = pack(0.5, 10);
        let mut oxidising = 0;
        for k in 1..=steps {
            let tele = p.step(10.0, Demand::Current(-c_rate * Q_AH), &env());
            assert!(
                !tele
                    .flags
                    .intersects(EventFlags::SURFACE_OUT_OF_RANGE | EventFlags::SOLVE_UNCONVERGED),
                "{c_rate} C at {} s: {:?}",
                10 * k,
                tele.flags
            );
            oxidising += usize::from(tele.i_rejected_a < 0.0);
        }
        assert!(oxidising > 0, "{c_rate} C never reached an outlet");
    }
}

/// An `Spm` drained past empty at 5 C is not flagged, and that is the test that chose the
/// flag's bounds. Past empty this model parks the surface **on** its clamp margin by
/// construction, and rounding puts it a hair outside — up to 2.4e-18 of `c_max` below the empty
/// edge across 2–5 C. A test against the margin flagged 41 of these 744 steps as a particle
/// past empty.
#[test]
fn an_spm_drained_past_empty_is_not_flagged_for_sitting_on_its_margin() {
    let mut p = spm_pack(0.2);
    let mut past_empty = 0;
    for k in 1..=744 {
        let tele = p.step(1.0, Demand::Current(5.0 * Q_AH), &env());
        past_empty += usize::from(tele.flags.contains(EventFlags::SOC_CLAMPED_LOW));
        assert!(
            !tele.flags.contains(EventFlags::SURFACE_OUT_OF_RANGE),
            "flagged at {k} s"
        );
    }
    assert!(
        past_empty > 600,
        "the run must really go past empty: {past_empty} steps"
    );
}

/// An `Spm` charged on past full at 3 C is **not** flagged: since Phase 13 slice A its
/// particles stop at their edges and the rest goes to the outlets, so the over-full surface
/// it used to reach cannot form (`docs/plans/phase-13-past-full.md`, "What the readings
/// say past full"). Before the slice this same drive was first flagged at 600–700 s, nine
/// minutes after the 4.2 V ceiling; the test was inverted then, and the control below is
/// what keeps it from passing on a run that never reached an edge.
#[test]
fn an_spm_charged_on_past_full_is_not_flagged_since_its_particles_stop_at_their_edges() {
    let mut p = spm_pack(0.5);
    let mut oxidising = 0;
    for k in 1..=100 {
        let tele = p.step(10.0, Demand::Current(-3.0 * Q_AH), &env());
        assert!(
            !tele.flags.contains(EventFlags::SURFACE_OUT_OF_RANGE),
            "flagged at {} s",
            10 * k
        );
        oxidising += usize::from(tele.i_rejected_a < 0.0);
    }
    assert!(
        oxidising > 0,
        "the electrolyte never oxidised: the run did not reach an outlet, so this proves nothing"
    );
}
