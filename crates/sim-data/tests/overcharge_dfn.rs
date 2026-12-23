//! Phase 13 slice C: the `Dfn` charged on past full (`docs/plans/phase-13-slice-c-dfn.md`),
//! scoring the predictions registered there.
//!
//! The shipped LG M50 on the recommended grid, on the threshold and on the plating reaction.
//! Read off the **state**, not off what the engine reports about it, as `overcharge_spm.rs` does.

use sim_core::dfn::{DEFAULT_NODES_NEGATIVE, DEFAULT_NODES_POSITIVE, DEFAULT_NODES_SEPARATOR};
use sim_core::spm::{mean_concentration, FARADAY_C_PER_MOL as F};
use sim_core::{
    AgingConfig, CellModelConfig, ChemistryParams, Demand, DfnState, ElectrodeParams, Env,
    EventFlags, Pack, PackConfig, PlatingModel, Scatter, ThermalConfig,
};

const LGM50: &str = include_str!("../../../chemistries/nmc_21700_lgm50.toml");
const ISO: ThermalConfig = ThermalConfig::Isothermal;

fn chem() -> ChemistryParams {
    sim_data::parse_chemistry(LGM50).expect("the shipped LG M50 parses")
}

fn env() -> Env {
    Env {
        t_ambient: 298.15,
        t_coolant: None,
    }
}

fn pack(parallel: u16, soc: f64, sigma: f64, thermal: ThermalConfig, reaction: bool) -> Pack {
    let mut c = chem();
    // The dendrite's short is a draw, and it drains the cell: not what is measured here.
    if let Some(pl) = c.dfn.as_mut().and_then(|d| d.plating.as_mut()) {
        pl.short_hazard_per_dead_ah = 0.0;
    }
    // Nor the drawn calendar and cycle fade, which move the charge scale the book is kept on.
    let a = c.aging.as_mut().expect("[aging]");
    a.cal_pre_exp = 0.0;
    a.cyc_fade_per_ah = 0.0;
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
        aging: reaction.then(|| AgingConfig {
            plating: PlatingModel::Reaction,
            ..AgingConfig::default()
        }),
        cell_model: CellModelConfig::Dfn {
            shells: 20,
            nodes_negative: DEFAULT_NODES_NEGATIVE,
            nodes_separator: DEFAULT_NODES_SEPARATOR,
            nodes_positive: DEFAULT_NODES_POSITIVE,
        },
    };
    Pack::new(&config, c).expect("builds")
}

fn states(p: &Pack) -> Vec<DfnState> {
    let v = serde_json::to_value(p.snapshot()).expect("a snapshot is JSON");
    let mut out = Vec::new();
    for g in v["pack"]["groups"].as_array().expect("groups") {
        for c in g["cells"].as_array().expect("cells") {
            let s = c["model"]["Dfn"].clone();
            out.push(serde_json::from_value(s).expect("a Dfn cell"));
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

fn bulk(profiles: &[Vec<f64>]) -> f64 {
    profiles.iter().map(|p| mean_concentration(p)).sum::<f64>() / profiles.len() as f64
}

/// The lithium book \[mol, per unit of the cell's own charge scale\]: the particles (which move
/// by `κ` times the charge), the metal — deposited or plated, reversible and dead — and what the
/// oxidation put in: `(particles, metal, oxidised)`, all on the particles' scale.
fn book(c: &ChemistryParams, s: &DfnState) -> (f64, f64, f64) {
    let spm = c.spm.as_ref().expect("[spm]");
    let (n, p) = (&spm.negative, &spm.positive);
    let k = kappa(c);
    let per_m2 = 3.0 * volume(c, n) / n.particle_radius_m / s.c_neg.len() as f64;
    let mut metal: f64 = s.metal_mol_m2.iter().sum();
    if let Some(pl) = &s.plating {
        metal += pl.reversible_mol_m2.iter().sum::<f64>() + pl.dead_mol_m2.iter().sum::<f64>();
    }
    (
        bulk(&s.c_neg) * volume(c, n) + bulk(&s.c_pos) * volume(c, p),
        k * metal * per_m2,
        k * s.oxidised_mol,
    )
}

/// The furthest any shell of any particle sits outside `[0, c_max]`, a fraction of `c_max`.
fn outside(c: &ChemistryParams, s: &DfnState) -> f64 {
    let spm = c.spm.as_ref().expect("[spm]");
    let worst = |cs: &[Vec<f64>], cmax: f64| {
        cs.iter()
            .flatten()
            .map(|&x| (-x).max(x - cmax).max(0.0) / cmax)
            .fold(0.0, f64::max)
    };
    worst(&s.c_neg, spm.negative.c_max_mol_per_m3)
        .max(worst(&s.c_pos, spm.positive.c_max_mol_per_m3))
}

/// `∫(U − T_ref·∂U/∂T)` of one electrode from 0 to `x`, exact over its two piecewise tables.
fn phi(e: &ElectrodeParams, t_ref: f64, x: f64) -> f64 {
    let area = |xs: &[f64], ys: &[f64]| {
        let mut sum = 0.0;
        for k in 1..xs.len() {
            let (a, b) = (xs[k - 1], xs[k]);
            if x <= a {
                break;
            }
            let hi = x.min(b);
            let slope = (ys[k] - ys[k - 1]) / (b - a);
            sum += ys[k - 1] * (hi - a) + 0.5 * slope * (hi - a) * (hi - a);
        }
        sum
    };
    area(&e.ocp.stoich, &e.ocp.volts)
        - e.entropic
            .as_ref()
            .map_or(0.0, |t| t_ref * area(&t.stoich, &t.v_per_k))
}

/// The stored energy \[J\] at each electrode's **mean** stoichiometry, which is the potential the
/// engine's heat is measured against (`dfn::energy_voltage`); metal is lithium at 0 V.
fn stored_j(c: &ChemistryParams, s: &DfnState) -> f64 {
    let spm = c.spm.as_ref().expect("[spm]");
    let one = |e: &ElectrodeParams, cs: &[Vec<f64>]| {
        F * e.c_max_mol_per_m3 * volume(c, e) * phi(e, spm.t_ref_k, bulk(cs) / e.c_max_mol_per_m3)
    };
    -(one(&spm.positive, &s.c_pos) + one(&spm.negative, &s.c_neg)) / kappa(c)
}

/// A BMS-off constant-current charge from `soc = 0.95`, `push_ah` past the start, at 1 s.
struct Overcharge {
    worst_outside: f64,
    worst_book: f64,
    worst_book_without: f64,
    unconverged: Vec<usize>,
    flagged_surface: usize,
    soc_out: usize,
    v_max: f64,
    ledger_j: f64,
    heat_j: f64,
    /// What the oxidation's booking adds to the heat \[J\]: the ledger's own control.
    oxidation_j: f64,
    /// The first step on which metal deposited, and on which the electrolyte oxidised.
    first: (Option<usize>, Option<usize>),
    end: DfnState,
    pack: Pack,
}

fn overcharge(c_rate: f64, push_ah: f64, reaction: bool) -> Overcharge {
    let c = chem();
    let q = c.cell.capacity_ah;
    let p = pack(1, 0.95, 0.0, ISO, reaction);
    let s0 = states(&p)[0].clone();
    let mut r = Overcharge {
        worst_outside: 0.0,
        worst_book: 0.0,
        worst_book_without: 0.0,
        unconverged: Vec::new(),
        flagged_surface: 0,
        soc_out: 0,
        v_max: 0.0,
        ledger_j: 0.0,
        heat_j: 0.0,
        oxidation_j: 0.0,
        first: (None, None),
        end: s0.clone(),
        pack: p,
    };
    let n0 = book(&c, &s0).0;
    let (mut elec, mut passed) = (0.0, 0.0);
    for k in 0..(push_ah * 3600.0 / (c_rate * q)).ceil() as usize {
        let t = r.pack.step(1.0, Demand::Current(-c_rate * q), &env());
        passed += c_rate * q * kappa(&c) / F;
        elec += t.v_terminal * t.i_actual;
        r.heat_j += t.q_gen_w;
        r.v_max = r.v_max.max(t.v_terminal);
        if t.flags.contains(EventFlags::SOLVE_UNCONVERGED) {
            r.unconverged.push(k);
        }
        r.flagged_surface += usize::from(t.flags.contains(EventFlags::SURFACE_OUT_OF_RANGE));
        r.soc_out += usize::from(!(0.0..=1.0).contains(&t.soc_true));
        let s = states(&r.pack).swap_remove(0);
        r.worst_outside = r.worst_outside.max(outside(&c, &s));
        let (particles, metal, oxidised) = book(&c, &s);
        r.worst_book = r
            .worst_book
            .max((particles - n0 + metal - oxidised).abs() / passed);
        r.worst_book_without = r.worst_book_without.max((particles - n0).abs() / passed);
        if metal > 0.0 {
            r.first.0.get_or_insert(k);
        }
        if oxidised > 0.0 {
            r.first.1.get_or_insert(k);
        }
        let spm = c.spm.as_ref().expect("[spm]");
        let y = bulk(&s.c_pos) / spm.positive.c_max_mol_per_m3;
        r.oxidation_j += F
            * (s.oxidised_mol - r.end.oxidised_mol)
            * sim_core::spm::ocp_lookup(&spm.positive.ocp, y);
        r.end = s;
    }
    r.ledger_j = (stored_j(&c, &s0) - stored_j(&c, &r.end)) - elec - r.heat_j;
    r
}

/// Predictions 2 to 5: both rates, threshold and reaction, 3.5 A·h from 0.95.
#[test]
fn predictions_2_to_5_stocks_convergence_book_and_ledger() {
    let runs = std::thread::scope(|sc| {
        [(1.0, false), (3.0, false), (1.0, true), (3.0, true)]
            .map(|(rate, rx)| (rate, rx, sc.spawn(move || overcharge(rate, 3.5, rx))))
            .map(|(rate, rx, h)| (rate, rx, h.join().unwrap()))
    });
    for (rate, rx, r) in &runs {
        println!(
            "{rate}C reaction {rx}: outside {:.2e}; book {:.2e} ({:.2e} without); unconverged {} \
             {:?}; surface flags {}, soc out {}; ledger {:.2} J of {:.0} J (oxidation {:.0} J); \
             first metal/ox {:?}; V to {:.3}; {:?} mol",
            r.worst_outside,
            r.worst_book,
            r.worst_book_without,
            r.unconverged.len(),
            r.unconverged.iter().take(6).collect::<Vec<_>>(),
            r.flagged_surface,
            r.soc_out,
            r.ledger_j,
            r.heat_j,
            r.oxidation_j,
            r.first,
            r.v_max,
            book(&chem(), &r.end),
        );
        let arm = format!("{rate}C, reaction {rx}");
        assert!(r.first.0.is_some() && r.first.1.is_some(), "{arm}");
        assert!(r.worst_outside <= 1e-9, "{arm}: {:e}", r.worst_outside);
        assert!(r.unconverged.is_empty(), "{arm}: {:?}", r.unconverged);
        assert_eq!((r.flagged_surface, r.soc_out), (0, 0), "{arm}");
        assert!(r.worst_book <= 1e-7, "{arm}: book {:e}", r.worst_book);
        assert!(r.worst_book_without > 1e-2, "{arm}: the outlets do nothing");
        assert!(
            r.ledger_j.abs() < 0.01 * r.heat_j,
            "{arm}: {} J",
            r.ledger_j
        );
        assert!(
            r.oxidation_j > 10.0 * r.ledger_j.abs(),
            "{arm}: the ledger would close without the oxidation's booking too"
        );
    }
}

/// Prediction 6. Not timed.
#[test]
fn prediction_6_an_overcharge_reaches_runaway() {
    let net = ThermalConfig::Network {
        k_neighbor_w_per_k: 0.0,
    };
    let q = chem().cell.capacity_ah;
    let runs = std::thread::scope(|sc| {
        [(1.0, false), (3.0, false), (1.0, true)]
            .map(|(rate, rx)| {
                let run = move || {
                    let mut p = pack(1, 0.95, 0.0, net, rx);
                    let (mut hot, mut un) = (0.0_f64, 0);
                    for k in 0..(4.0 * 3600.0 / (rate * q)) as usize {
                        let t = p.step(1.0, Demand::Current(-rate * q), &env());
                        hot = hot.max(t.t_max);
                        un += usize::from(t.flags.contains(EventFlags::SOLVE_UNCONVERGED));
                        if t.flags.contains(EventFlags::THERMAL_RUNAWAY) {
                            return (Some(k + 1), hot, un);
                        }
                    }
                    (None, hot, un)
                };
                (rate, rx, sc.spawn(run))
            })
            .map(|(rate, rx, h)| (rate, rx, h.join().unwrap()))
    });
    for (rate, rx, (at, hot, un)) in runs {
        println!("{rate}C reaction {rx}: runaway at {at:?} s, {hot:.1} K, unconverged {un}");
        assert!(at.is_some() && un == 0, "{rate}C reaction {rx}");
    }
}

/// Prediction 7: a 1C discharge after the overcharge. Every step converges and it reaches the
/// cut-off, and after the 1C run it leaves no metal, as predicted. **After the 3C overcharge**, which the
/// prediction did not name, the node at the separator
/// still holds a quarter of the metal at the cut-off, stripping no faster than its law; it goes
/// into the graphite at rest.
#[test]
fn prediction_7_a_cell_stopped_at_its_edges_gives_the_lithium_back() {
    let c = chem();
    let q = c.cell.capacity_ah;
    std::thread::scope(|sc| {
        for (rate, rx) in [(1.0, false), (3.0, false), (1.0, true)] {
            let c = &c;
            sc.spawn(move || {
                let r = overcharge(rate, 2.4, rx);
                let mut p = r.pack;
                let (mut un, mut steps, mut v, mut gone) = (0, 0, f64::INFINITY, None);
                while v > c.cell.v_min && steps < 9_000 {
                    let t = p.step(1.0, Demand::Current(q), &env());
                    v = t.v_terminal;
                    steps += 1;
                    un += usize::from(t.flags.contains(EventFlags::SOLVE_UNCONVERGED));
                    if gone.is_none() && states(&p)[0].metal_mol_m2.iter().all(|&m| m == 0.0) {
                        gone = Some(steps);
                    }
                }
                println!("{rate}C reaction {rx}: {steps} s to {v:.3} V, unconverged {un}, metal gone at {gone:?}");
                assert_eq!(un, 0);
                assert!(v <= c.cell.v_min);
                let left = |p: &Pack| states(p)[0].metal_mol_m2.iter().sum::<f64>();
                assert_eq!(gone.is_none(), rate == 3.0);
                if gone.is_none() {
                    let at_cut_off = left(&p);
                    for _ in 0..120 {
                        p.step(60.0, Demand::Rest, &env());
                    }
                    println!("metal {at_cut_off:.3e} at the cut-off, {:.3e} two hours on", left(&p));
                    assert!(left(&p) < 0.2 * at_cut_off);
                }
            });
        }
    });
}

/// Prediction 8: a parallel pair and a voltage hold, started past full.
#[test]
fn prediction_8_the_pack_converges_past_full() {
    let c = chem();
    let q = c.cell.capacity_ah;
    let (single, pair) = std::thread::scope(|sc| {
        let a = sc.spawn(|| overcharge(1.0, 1.5, false).pack.snapshot());
        let b = sc.spawn(|| {
            let mut p = pack(2, 0.95, 0.03, ISO, false);
            for _ in 0..(1.5 * 3600.0 / q) as usize {
                p.step(1.0, Demand::Current(-2.0 * q), &env());
            }
            assert!(states(&p)
                .iter()
                .all(|s| s.metal_mol_m2.iter().any(|&m| m > 0.0)));
            p.snapshot()
        });
        (a.join().unwrap(), b.join().unwrap())
    });
    let mut cases = Vec::new();
    for dt in [1.0, 900.0, 3600.0] {
        cases.push(("1S2P charging", &pair, Demand::Current(-2.0 * q), dt));
        cases.push(("held at 4.2 V", &single, Demand::Voltage(4.2), dt));
        cases.push(("1S2P discharging", &pair, Demand::Current(q), dt));
    }
    let bad = std::thread::scope(|sc| {
        let runs: Vec<_> = cases
            .iter()
            .map(|&(name, snap, demand, dt)| {
                let c = &c;
                let h = sc.spawn(move || {
                    let mut p = Pack::restore(snap).expect("restores");
                    // Two of an hour's discharge steps empty the pair; past that it is the
                    // reversal's regime, not this slice's.
                    let n = if dt > 1000.0 { 2 } else { 4 };
                    let (mut un, mut worst, mut i, mut v) = (0, 0.0_f64, 0.0, 0.0);
                    for _ in 0..n {
                        let t = p.step(dt, demand, &env());
                        (i, v) = (t.i_actual, t.v_terminal);
                        un += usize::from(t.flags.contains(EventFlags::SOLVE_UNCONVERGED));
                        for s in states(&p) {
                            worst = worst.max(outside(c, &s));
                        }
                    }
                    (un, worst, i, v)
                });
                (name, dt, h)
            })
            .collect();
        let mut bad = Vec::new();
        for (name, dt, h) in runs {
            let (un, worst, i, v) = h.join().unwrap();
            println!("{name}, dt {dt}: unconverged {un}, outside {worst:.2e}, {i:.3} A {v:.4} V");
            if un > 0 || worst > 1e-9 {
                bad.push((name, dt, un, worst));
            }
        }
        bad
    });
    assert!(bad.is_empty(), "{bad:?}");
}

/// Prediction 9, the Jacobian: against a central difference of the residual, in a state that
/// holds nodes at their edge, deposits and oxidises, and one that strips.
#[test]
fn prediction_9_the_jacobian_matches_past_full() {
    use sim_core::dfn::probe::{jacobian_pair_as, Health};
    let c = chem();
    let q = c.cell.capacity_ah;
    let (spm, dfn) = (c.spm.as_ref().unwrap(), c.dfn.as_ref().unwrap());
    let health = Health {
        eff_r0_factor: 1.0,
        eff_capacity_ah: q,
    };
    for rx in [false, true] {
        let mut p = overcharge(1.0, 2.0, rx).pack;
        for (name, i) in [("charging", -q), ("stripping", 0.2 * q)] {
            // Settled on the current, so the field the comparison is taken at is a solve's.
            for _ in 0..3 {
                p.step(1.0, Demand::Current(i), &env());
            }
            let s = &states(&p)[0];
            for form in [false, true] {
                let (m, a, n) = jacobian_pair_as(s, spm, dfn, health, i, 1.0, 1.0e-6, form);
                let mut worst = (0.0_f64, 0, 0);
                for row in 0..m {
                    let scale = (0..m).map(|k| a[row * m + k].abs()).fold(0.0, f64::max);
                    for col in 0..m {
                        let d = (a[row * m + col] - n[row * m + col]).abs() / scale;
                        if d > worst.0 {
                            worst = (d, row, col);
                        }
                    }
                }
                println!("reaction {rx}, {name}, potential rows {form}: worst {worst:?}");
                assert!(worst.0 < 1.0e-5, "reaction {rx}, {name}, {form}: {worst:?}");
            }
        }
    }
}

/// A snapshot taken while a cell deposits, oxidises and then strips continues bit for bit.
#[test]
fn a_snapshot_past_full_continues_bit_for_bit() {
    let q = chem().cell.capacity_ah;
    let mut p = overcharge(1.0, 1.5, false).pack;
    let json = serde_json::to_string(&p.snapshot()).unwrap();
    let mut twin = Pack::restore(&serde_json::from_str(&json).unwrap()).unwrap();
    for k in 0..60 {
        let d = Demand::Current(if k < 20 { -q } else { q });
        assert_eq!(
            p.step(1.0, d, &env()),
            twin.step(1.0, d, &env()),
            "step {k}"
        );
    }
    assert_eq!(states(&p), states(&twin));
}

/// Past full the readings mean what the `Spm`'s do: `i_rejected_a` is the oxidation's current,
/// and the metal is stored charge that a rest puts into whatever graphite has room.
#[test]
fn the_readings_past_full_are_the_other_porous_models() {
    let q = chem().cell.capacity_ah;
    let mut p = overcharge(1.0, 1.2, false).pack;
    let before = states(&p).swap_remove(0);
    let t = p.step(1.0, Demand::Current(-q), &env());
    let after = states(&p).swap_remove(0);
    let ox_a = (after.oxidised_mol - before.oxidised_mol) * F;
    assert!(ox_a > 0.0 && (t.i_rejected_a + ox_a).abs() < 1e-9 * q);
    assert!(t.flags.contains(EventFlags::SOC_CLAMPED_HIGH));
    assert_eq!(t.soc_true, 1.0);
}
