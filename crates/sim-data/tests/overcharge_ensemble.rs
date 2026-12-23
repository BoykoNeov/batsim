//! Phase 13 slice B: the many-particle cell charged on past full
//! (`docs/plans/phase-13-slice-b-ensemble.md`), scoring the predictions registered there.
//!
//! The shipped LFP cell, twenty particles. Its positive is empty the moment the cell reads full,
//! so it is the cleanest test of the positive's outlet: before this slice its particles went to
//! −0.77 of a stoichiometry (`docs/plans/phase-13-spike.md`). Read off the **state**, not off
//! what the engine reports about it, as `overcharge_spm.rs` does.

use sim_core::spm::{mean_concentration, FARADAY_C_PER_MOL as F};
use sim_core::{
    CellModelConfig, ChemistryParams, Demand, ElectrodeParams, EnsembleState, Env, EventFlags,
    Pack, PackConfig, Scatter, ThermalConfig,
};

const LFP: &str = include_str!("../../../chemistries/lfp_26650_prada2013.toml");
const LGM50: &str = include_str!("../../../chemistries/nmc_21700_lgm50.toml");
const ISO: ThermalConfig = ThermalConfig::Isothermal;

fn lfp() -> ChemistryParams {
    sim_data::parse_chemistry(LFP).expect("the shipped LFP parses")
}

fn env() -> Env {
    Env {
        t_ambient: 298.15,
        t_coolant: None,
    }
}

fn pack(c: ChemistryParams, parallel: u16, soc: f64, sigma: f64, thermal: ThermalConfig) -> Pack {
    let config = PackConfig {
        series: 1,
        parallel,
        initial_soc: soc,
        initial_temp_k: 298.15,
        seed: 9,
        scatter: Scatter {
            capacity_sigma: sigma,
            r0_sigma: sigma,
        },
        thermal,
        bms: None,
        aging: None,
        cell_model: CellModelConfig::SpmEnsemble {
            shells: 20,
            particles: 20,
            radius_sigma: 0.2,
        },
    };
    Pack::new(&config, c).expect("builds")
}

fn states(p: &Pack) -> Vec<EnsembleState> {
    let v = serde_json::to_value(p.snapshot()).expect("a snapshot is JSON");
    let mut out = Vec::new();
    for g in v["pack"]["groups"].as_array().expect("groups") {
        for c in g["cells"].as_array().expect("cells") {
            let s = c["model"]["SpmEnsemble"].clone();
            out.push(serde_json::from_value(s).expect("a many-particle cell"));
        }
    }
    out
}

fn volume(c: &ChemistryParams, e: &ElectrodeParams) -> f64 {
    e.active_volume_fraction * c.spm.as_ref().expect("[spm]").electrode_area_m2 * e.thickness_m
}

fn kappa(c: &ChemistryParams) -> f64 {
    let n = &c.spm.as_ref().expect("[spm]").negative;
    (n.stoich_max - n.stoich_min) * n.c_max_mol_per_m3 * volume(c, n) * F
        / 3600.0
        / c.cell.capacity_ah
}

/// The lithium in the two electrodes' particles \[mol\].
fn particles_mol(c: &ChemistryParams, s: &EnsembleState) -> f64 {
    let spm = c.spm.as_ref().expect("[spm]");
    let (sh, n) = (s.c_neg.len(), s.radii_m.len());
    let pos: f64 = s.c_pos.chunks(sh).map(mean_concentration).sum::<f64>() / n as f64;
    mean_concentration(&s.c_neg) * volume(c, &spm.negative) + pos * volume(c, &spm.positive)
}

/// The furthest any shell of any particle sits outside `[0, c_max]`, a fraction of `c_max`.
fn outside(c: &ChemistryParams, s: &EnsembleState) -> f64 {
    let spm = c.spm.as_ref().expect("[spm]");
    let worst = |cs: &[f64], cmax: f64| {
        cs.iter()
            .map(|&x| (-x).max(x - cmax).max(0.0) / cmax)
            .fold(0.0, f64::max)
    };
    worst(&s.c_neg, spm.negative.c_max_mol_per_m3)
        .max(worst(&s.c_pos, spm.positive.c_max_mol_per_m3))
}

/// How many positive particles sit with their surface at empty: the surface extrapolated along
/// each one's own share, as the engine reads it.
fn at_edge(c: &ChemistryParams, s: &EnsembleState) -> usize {
    let spm = c.spm.as_ref().expect("[spm]");
    let (sh, n) = (s.c_neg.len(), s.radii_m.len());
    let e = &spm.positive;
    let d_s = e.diffusivity_m2_per_s;
    (0..n)
        .filter(|&k| {
            let r = s.radii_m[k];
            let area = 3.0 * volume(c, e) / n as f64 / r;
            let j = -kappa(c) * s.i_particles_last[k] / (area * F);
            let surface = s.c_pos[(k + 1) * sh - 1] - 0.5 * (r / sh as f64) * j / d_s;
            surface <= 1.001e-6 * e.c_max_mol_per_m3
        })
        .count()
}

/// The cell's stored energy \[J\], shell by shell, as `ensemble.rs`'s ledger counts it: the
/// regular solution's `∫(U − T·∂U/∂T)`, whose logarithm cancels, and the graphite's table.
/// Deposited metal is lithium at 0 V; the oxidised electrolyte stores nothing.
fn stored_j(c: &ChemistryParams, s: &EnsembleState) -> f64 {
    let spm = c.spm.as_ref().expect("[spm]");
    let rs = spm.positive.regular_solution.as_ref().expect("two-phase");
    let phi_p = |y: f64| rs.u0_v * y - rs.omega_ev * (y - y * y);
    let tab = &spm.negative.ocp;
    let phi_n = |x: f64| {
        let mut e = 0.0;
        for k in 1..tab.stoich.len() {
            let (a, b) = (tab.stoich[k - 1], tab.stoich[k]);
            if x <= a {
                break;
            }
            let hi = x.min(b);
            let slope = (tab.volts[k] - tab.volts[k - 1]) / (b - a);
            e += tab.volts[k - 1] * (hi - a) + 0.5 * slope * (hi - a) * (hi - a);
        }
        e
    };
    let (sh, n) = (s.c_neg.len(), s.radii_m.len());
    let w = |i: usize| (((i + 1) as f64).powi(3) - (i as f64).powi(3)) / (sh as f64).powi(3);
    let (cn, cp) = (spm.negative.c_max_mol_per_m3, spm.positive.c_max_mol_per_m3);
    let mut e = 0.0;
    for p in s.c_pos.chunks(sh) {
        for (i, x) in p.iter().enumerate() {
            e -= F * cp * volume(c, &spm.positive) / n as f64 * w(i) * phi_p(x / cp);
        }
    }
    for (i, x) in s.c_neg.iter().enumerate() {
        e -= F * cn * volume(c, &spm.negative) * w(i) * phi_n(x / cn);
    }
    e / kappa(c)
}

/// A BMS-off constant-current charge from `soc = 0.95`, `push_ah` past the start, at 1 s.
struct Overcharge {
    worst_outside: f64,
    worst_book: f64,
    worst_book_without: f64,
    unconverged: usize,
    flagged_surface: usize,
    soc_out: usize,
    /// The fewest particles at their edges on any step that oxidised.
    fewest_at_edge_oxidising: usize,
    v_max: f64,
    ledger_j: f64,
    heat_j: f64,
    outlets_j: f64,
    end: EnsembleState,
    pack: Pack,
}

fn overcharge(c_rate: f64, push_ah: f64) -> Overcharge {
    let c = lfp();
    let q = c.cell.capacity_ah;
    let p = pack(lfp(), 1, 0.95, 0.0, ISO);
    let s0 = states(&p)[0].clone();
    let mut r = Overcharge {
        worst_outside: 0.0,
        worst_book: 0.0,
        worst_book_without: 0.0,
        unconverged: 0,
        flagged_surface: 0,
        soc_out: 0,
        fewest_at_edge_oxidising: usize::MAX,
        v_max: 0.0,
        ledger_j: 0.0,
        heat_j: 0.0,
        outlets_j: 0.0,
        end: s0.clone(),
        pack: p,
    };
    let n0 = particles_mol(&c, &s0);
    let (mut elec, mut passed) = (0.0, 0.0);
    for _ in 0..(push_ah * 3600.0 / (c_rate * q)).ceil() as usize {
        let t = r.pack.step(1.0, Demand::Current(-c_rate * q), &env());
        passed += c_rate * q * kappa(&c) / F;
        elec += t.v_terminal * t.i_actual;
        r.heat_j += t.q_gen_w;
        r.v_max = r.v_max.max(t.v_terminal);
        r.unconverged += usize::from(t.flags.contains(EventFlags::SOLVE_UNCONVERGED));
        r.flagged_surface += usize::from(t.flags.contains(EventFlags::SURFACE_OUT_OF_RANGE));
        r.soc_out += usize::from(!(0.0..=1.0).contains(&t.soc_true));
        let s = states(&r.pack).swap_remove(0);
        r.worst_outside = r.worst_outside.max(outside(&c, &s));
        let d = particles_mol(&c, &s) - n0;
        r.worst_book = r
            .worst_book
            .max((d + s.metal_mol - s.oxidised_mol).abs() / passed);
        r.worst_book_without = r.worst_book_without.max(d.abs() / passed);
        let edge = at_edge(&c, &s);
        if s.i_oxidise_last < 0.0 {
            r.fewest_at_edge_oxidising = r.fewest_at_edge_oxidising.min(edge);
        }
        // What each outlet's charge would be worth at its electrode's own potential, which
        // is what the heat would miss if it were booked there (the control below).
        r.outlets_j += F / kappa(&c) * (s.oxidised_mol - r.end.oxidised_mol) * 3.42;
        r.end = s;
    }
    r.ledger_j = (stored_j(&c, &s0) - stored_j(&c, &r.end)) - elec - r.heat_j;
    r
}

/// Predictions 2 to 5. Pushed 1.2 A·h from 0.95, so both outlets run at 1C and at 3C.
#[test]
fn predictions_2_to_5_stocks_books_ledger_and_the_order_of_the_outlets() {
    let runs = std::thread::scope(|sc| {
        [1.0, 3.0]
            .map(|rate| (rate, sc.spawn(move || overcharge(rate, 1.2))))
            .map(|(rate, h)| (rate, h.join().unwrap()))
    });
    for (rate, r) in runs {
        println!(
            "{rate}C: outside {:.2e}; book {:.2e} ({:.2e} without the outlets); metal {:.3e} mol, \
             oxidised {:.3e} mol; unconverged {}, surface flags {}, soc out {}; ledger {:.3} J of \
             {:.0} J heat (outlets {:.0} J); fewest at edge while \
             oxidising {}; V to {:.3}",
            r.worst_outside,
            r.worst_book,
            r.worst_book_without,
            r.end.metal_mol,
            r.end.oxidised_mol,
            r.unconverged,
            r.flagged_surface,
            r.soc_out,
            r.ledger_j,
            r.heat_j,
            r.outlets_j,
            r.fewest_at_edge_oxidising,
            r.v_max
        );
        assert!(r.end.metal_mol > 0.0 && r.end.oxidised_mol > 0.0, "{rate}C");
        assert!(r.worst_outside <= 1e-12, "{rate}C: {:e}", r.worst_outside);
        assert_eq!((r.unconverged, r.soc_out), (0, 0), "{rate}C");
        assert!(r.worst_book <= 1e-9, "{rate}C: book {:e}", r.worst_book);
        assert!(
            r.worst_book_without > 1e-3,
            "{rate}C: the outlets do nothing"
        );
        assert!(
            r.ledger_j.abs() < 0.01 * r.heat_j,
            "{rate}C: the ledger is {} J out",
            r.ledger_j
        );
        assert!(
            r.outlets_j > 10.0 * r.ledger_j.abs(),
            "{rate}C: the ledger would close without the oxidation's booking too"
        );
        assert_eq!(
            r.fewest_at_edge_oxidising, 20,
            "{rate}C: the electrolyte oxidised while a particle had room"
        );
    }
}

/// Prediction 6, missed at the rates it named and met above them: an exposed cell sheds an LFP
/// overcharge's heat. At 1C the electrolyte's work is about 12 W into 0.35 W/K — 34 K of rise —
/// and at 3C 104 K, short of the 125 K to onset; at 5C it ignites.
#[test]
fn prediction_6_an_overcharge_reaches_runaway() {
    let net = ThermalConfig::Network {
        k_neighbor_w_per_k: 0.0,
    };
    let q = lfp().cell.capacity_ah;
    let runs = std::thread::scope(|sc| {
        [1.0, 3.0, 5.0]
            .map(|rate| {
                let run = move || {
                    let mut p = pack(lfp(), 1, 0.95, 0.0, net);
                    let mut hot = 0.0_f64;
                    for k in 0..(5400.0 / rate) as usize {
                        let t = p.step(1.0, Demand::Current(-rate * q), &env());
                        hot = hot.max(t.t_max);
                        if t.flags.contains(EventFlags::THERMAL_RUNAWAY) {
                            return (Some(k + 1), hot);
                        }
                    }
                    (None, hot)
                };
                (rate, sc.spawn(run))
            })
            .map(|(rate, h)| (rate, h.join().unwrap()))
    });
    for (rate, (at, hot)) in runs {
        println!("{rate}C: runaway at {at:?} s, hottest {hot:.1} K");
        assert_eq!(at.is_some(), rate == 5.0, "{rate}C: hottest {hot} K");
    }
}

/// Prediction 7: a 1C discharge after the overcharge.
#[test]
fn prediction_7_a_cell_stopped_at_its_edges_gives_the_lithium_back() {
    let c = lfp();
    let q = c.cell.capacity_ah;
    let r = overcharge(1.0, 0.9);
    let mut p = r.pack;
    let mut last = r.end;
    assert!(last.metal_mol > 0.0 && last.oxidised_mol > 0.0);
    let (mut unconverged, mut early, mut steps, mut v) = (0, 0, 0, f64::INFINITY);
    while v > c.cell.v_min && steps < 8_000 {
        let t = p.step(1.0, Demand::Current(q), &env());
        v = t.v_terminal;
        steps += 1;
        unconverged += usize::from(t.flags.contains(EventFlags::SOLVE_UNCONVERGED));
        let s = states(&p).swap_remove(0);
        let gave = mean_concentration(&s.c_neg) < mean_concentration(&last.c_neg);
        early += usize::from(s.metal_mol > 0.0 && gave);
        last = s;
    }
    println!(
        "discharged in {steps} s to {v:.3} V, unconverged {unconverged}, gave early {early}, \
         metal left {:.2e}",
        last.metal_mol
    );
    assert_eq!((unconverged, early), (0, 0));
    assert_eq!(last.metal_mol, 0.0);
    assert!(v <= c.cell.v_min);
}

/// Prediction 8: a parallel pair and a voltage hold, started past full.
#[test]
fn prediction_8_the_pack_converges_past_full() {
    let c = lfp();
    let q = c.cell.capacity_ah;
    let (single, pair) = std::thread::scope(|sc| {
        let a = sc.spawn(|| overcharge(1.0, 0.9).pack.snapshot());
        let b = sc.spawn(|| {
            let mut p = pack(lfp(), 2, 0.95, 0.03, ISO);
            for _ in 0..(0.9 * 3600.0 / lfp().cell.capacity_ah) as usize {
                p.step(1.0, Demand::Current(-2.0 * q), &env());
            }
            assert!(states(&p).iter().all(|s| s.metal_mol > 0.0));
            p.snapshot()
        });
        (a.join().unwrap(), b.join().unwrap())
    });
    let mut cases = Vec::new();
    for dt in [1.0, 900.0, 3600.0] {
        cases.push(("1S2P charging", &pair, Demand::Current(-2.0 * q), dt, true));
        cases.push(("held at 3.5 V", &single, Demand::Voltage(3.5), dt, true));
        // At an hour the discharge re-enters the two-phase curve, past this cell's recorded
        // long-step limit: printed, not barred.
        let barred = dt < 3600.0;
        cases.push(("1S2P discharging", &pair, Demand::Current(q), dt, barred));
    }
    std::thread::scope(|sc| {
        let runs: Vec<_> = cases
            .iter()
            .map(|&(name, snap, demand, dt, barred)| {
                let c = &c;
                let h = sc.spawn(move || {
                    let mut p = Pack::restore(snap).expect("restores");
                    let (mut un, mut worst, mut i) = (0, 0.0_f64, 0.0);
                    for _ in 0..4 {
                        let t = p.step(dt, demand, &env());
                        i = t.i_actual;
                        un += usize::from(t.flags.contains(EventFlags::SOLVE_UNCONVERGED));
                        for s in states(&p) {
                            worst = worst.max(outside(c, &s));
                        }
                    }
                    (un, worst, i)
                });
                (name, dt, barred, h)
            })
            .collect();
        let mut bad = Vec::new();
        for (name, dt, barred, h) in runs {
            let (un, worst, i) = h.join().unwrap();
            println!("{name}, dt {dt}: unconverged {un} of 4, outside {worst:.2e}, {i:.3} A");
            if barred && (un > 0 || worst > 1e-12) {
                bad.push((name, dt, un, worst));
            }
        }
        assert!(bad.is_empty(), "{bad:?}");
    });
}

/// Positive particle `k`'s potential \[V\] off the state at 298.15 K: the regular solution at its
/// surface plus its Butler–Volmer overpotential at the share it last carried.
fn particle_potential(c: &ChemistryParams, s: &EnsembleState, k: usize) -> f64 {
    let spm = c.spm.as_ref().expect("[spm]");
    let e = &spm.positive;
    let rs = e.regular_solution.as_ref().expect("two-phase");
    let kt = 8.314_462_618 * 298.15 / F;
    let (sh, n, r) = (s.c_neg.len(), s.radii_m.len(), s.radii_m[k]);
    let area = 3.0 * volume(c, e) / n as f64 / r;
    let i_s = -s.i_particles_last[k] / area;
    let j = kappa(c) * i_s / F;
    let cs = s.c_pos[(k + 1) * sh - 1] - 0.5 * (r / sh as f64) * j / e.diffusivity_m2_per_s;
    let i0 = e.m_ref * (spm.c_e_mol_per_m3 * cs * (e.c_max_mol_per_m3 - cs)).sqrt();
    let y = cs / e.c_max_mol_per_m3;
    rs.u0_v - kt * (y / (1.0 - y)).ln() - rs.omega_ev * (1.0 - 2.0 * y)
        + 2.0 * kt * (i_s / (2.0 * i0)).asinh()
}

/// Prediction 11, `U_ox`'s sizing rule: 0.2 V above the highest positive potential the window
/// reaches at the rated charge.
#[test]
fn the_onset_clears_the_window_at_the_rated_charge() {
    let c = lfp();
    let q = c.cell.capacity_ah;
    let mut p = pack(lfp(), 1, 0.0, 0.0, ISO);
    let mut top = 0.0_f64;
    let mut t = p.step(1.0, Demand::Current(-c.cell.max_charge_c * q), &env());
    while t.soc_true < 1.0 {
        top = top.max(particle_potential(&c, &states(&p)[0], 0));
        t = p.step(1.0, Demand::Current(-c.cell.max_charge_c * q), &env());
    }
    println!("highest positive potential in the window at 1C: {top:.3} V");
    assert!(top > 3.42);
    assert!(top + 0.2 <= c.spm.unwrap().overcharge.oxidation_onset_v);
}

/// The heat a long step books: one that carries the cell from inside its window to oxidising
/// lands where one-second steps do.
#[test]
fn a_long_step_across_full_makes_the_heat_short_ones_do() {
    let net = ThermalConfig::Network {
        k_neighbor_w_per_k: 0.0,
    };
    let q = lfp().cell.capacity_ah;
    let end = |dt: f64| {
        let mut p = pack(lfp(), 1, 0.95, 0.0, net);
        let mut t = 0.0;
        for _ in 0..(900.0 / dt) as usize {
            t = p.step(dt, Demand::Current(-q), &env()).t_max;
        }
        t
    };
    let t = std::thread::scope(|sc| {
        [1.0, 10.0, 100.0, 300.0, 900.0]
            .map(|dt| sc.spawn(move || end(dt)))
            .map(|h| h.join().unwrap())
    });
    println!("after 900 s at 1C from 0.95, at 1/10/100/300/900 s: {t:.3?} K");
    // 329.45 K at 1 s; 330.35 K at 300 s. One 900 s step (325.2 K) is not barred: it spreads a
    // heat that starts partway through the step over three of the cell's time constants.
    for (k, &hot) in t.iter().enumerate().take(4).skip(1) {
        assert!(
            (hot - t[0]).abs() < 1.5,
            "arm {k}: {hot} K against {} K",
            t[0]
        );
    }
}

/// A many-particle cell whose positive reaches the onset **before** its particles are empty —
/// the LG M50 — shares the current between them and the electrolyte, the split's other branch:
/// the stocks, the book and convergence hold there too, at one sub-step and at many, and a
/// snapshot taken inside it continues bit for bit.
#[test]
fn the_electrolyte_shares_the_current_where_the_onset_comes_first() {
    let c = || sim_data::parse_chemistry(LGM50).expect("LG M50 parses");
    let k = kappa(&c());
    let q = c().cell.capacity_ah;
    std::thread::scope(|sc| {
        for dt in [1.0, 60.0] {
            sc.spawn(move || {
                let mut p = pack(c(), 1, 0.98, 0.0, ISO);
                let n0 = particles_mol(&c(), &states(&p)[0]);
                let (mut shared, mut worst, mut book, mut passed) = (0, 0.0_f64, 0.0_f64, 0.0);
                let steps = (2.6 * 3600.0 / q / dt) as usize;
                let mut twin = None;
                for n in 0..steps {
                    let t = p.step(dt, Demand::Current(-q), &env());
                    assert!(!t.flags.contains(EventFlags::SOLVE_UNCONVERGED), "step {n}");
                    if n == steps - 20 {
                        let json = serde_json::to_string(&p.snapshot()).unwrap();
                        let snap = serde_json::from_str(&json).unwrap();
                        twin = Some(Pack::restore(&snap).unwrap());
                    } else if let Some(tw) = &mut twin {
                        assert_eq!(t, tw.step(dt, Demand::Current(-q), &env()));
                    }
                    passed += q * dt * k / F;
                    let s = &states(&p)[0];
                    worst = worst.max(outside(&c(), s));
                    let d = particles_mol(&c(), s) + s.metal_mol - s.oxidised_mol - n0;
                    book = book.max(d.abs() / passed);
                    let took = s.i_particles_last.iter().filter(|&&x| x < 0.0).count();
                    shared += usize::from(s.i_oxidise_last < 0.0 && took == 20);
                }
                println!(
                    "dt {dt}: shared {shared} of {steps}; outside {worst:.1e}; book {book:.1e}"
                );
                assert!(shared > 0 && worst <= 1e-12 && book <= 1e-9);
            });
        }
    });
}
