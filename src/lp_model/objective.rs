//! Costs of the objective: unit costs per item, their layout in the columns, and the columns for the value of
//! the ending inventory and for changes from the previous plan.

use crate::schema::{CostWeights, HoldingCostBasis, SolverConfig};

use super::cost::{
    compute_pair_cost, compute_supply_unit_costs, profit_ss_penalty_cap, shortage_cost_at,
    weighted_supply_unit_costs, PairCost,
};
use super::demand::backlog_penalty;
use super::lp::FormulatedLp;
use super::{var_idx, LpModel, SLOT_E, SLOT_I, SLOT_P, SLOT_R, SLOT_SS, SLOT_U};

/// Objective coefficients per pair, before they are laid out in LP columns.
pub struct ObjectiveCoeffs {
    pub pairs: Vec<PairCost>,
    /// Cheapest unit cost to supply the pair, up to its raw materials.
    pub supply: Vec<f64>,
    /// Weekly safety-stock shortfall penalty.
    pub ss_penalty: Vec<f64>,
    /// Ceiling of the derived penalties that are not money (profit maximization; else infinite).
    pub ss_cap: f64,
    /// Value of one unit of ending inventory: `kappa * v`, or the master value in profit
    /// maximization (capped below v so that stocking up can never pay for itself).
    pub terminal_credit: Vec<f64>,
    /// Cost of one production run per maker (charged on the MILP's setup binaries).
    pub setup: Vec<f64>,
    /// Penalty per unit and week of open backlog (backorder SKUs).
    pub backlog: Vec<f64>,
    /// Weights already contained in the fields above, except for `pairs[p].shortage`; also apply to
    /// the costs per route and per alternate line, which are not listed here.
    pub weights: CostWeights,
}

impl ObjectiveCoeffs {
    /// Cost of one unit short in week `t`.
    pub fn shortage(&self, model: &LpModel, cfg: &SolverConfig, p: usize, t: usize) -> f64 {
        self.weights.shortage * shortage_cost_at(model, p, t, cfg, self.pairs[p].shortage)
    }

    /// Apply `config.cost_weights` to unweighted coefficients. The ending inventory keeps its value,
    /// limited to the weighted cost of supplying it, so that stocking up still never pays for itself.
    fn weighted(mut self, model: &LpModel, w: CostWeights) -> Self {
        if w == CostWeights::default() {
            return self;
        }
        for pc in &mut self.pairs {
            pc.hc *= w.holding;
            pc.prod *= w.production;
            pc.replen *= w.transport;
            pc.procure *= w.procurement;
        }
        let supply = weighted_supply_unit_costs(model, &self.pairs, w);
        for (p, supply) in supply.iter().enumerate() {
            self.ss_penalty[p] *= w.safety_stock;
            self.terminal_credit[p] = self.terminal_credit[p].min(0.99 * supply);
        }
        self.setup.iter_mut().for_each(|s| *s *= w.setup);
        self.backlog.iter_mut().for_each(|b| *b *= w.backlog);
        self.weights = w;
        self
    }
}

/// Coefficients the solver minimizes, i.e. [`unit_costs`] with `config.cost_weights`.
pub fn objective_coeffs(model: &LpModel, cfg: &SolverConfig) -> ObjectiveCoeffs {
    unit_costs(model, cfg).weighted(model, cfg.cost_weights)
}

/// Unit costs and penalties of every pair before weighting, as reported in `cost_summary`.
pub fn unit_costs(model: &LpModel, cfg: &SolverConfig) -> ObjectiveCoeffs {
    let n = model.n;
    let max_prio = model
        .lookups
        .allocation_priority_map
        .values()
        .copied()
        .max()
        .unwrap_or(0);
    let pairs: Vec<PairCost> = (0..n)
        .map(|p| compute_pair_cost(model, p, cfg, max_prio))
        .collect();
    let supply_unit_cost = compute_supply_unit_costs(model, &pairs);
    let kappa = cfg.terminal_inventory_value_ratio.clamp(0.0, 0.99);
    let ss_cap = profit_ss_penalty_cap(model, cfg, &pairs, &supply_unit_cost);

    let mut ss_penalty = vec![0.0; n];
    let mut terminal_credit = vec![0.0; n];
    for p in 0..n {
        let v = supply_unit_cost[p];
        let mut ss_pen = cfg.ss_violation_penalty;
        if v > 0.0 {
            ss_pen = ss_pen.max((cfg.ss_penalty_cost_ratio * v).min(0.5 * pairs[p].shortage));
        }
        if let Some(&own) = model.soft.ss_penalty.get(&p) {
            ss_pen = own;
        }
        ss_penalty[p] = ss_pen.min(ss_cap);
        let key = model.key(p);
        if v > 0.0 {
            terminal_credit[p] = match model.lookups.terminal_value_map.get(&key) {
                Some(&tv) if cfg.profit_maximization => tv.min(0.99 * v),
                _ => kappa * v,
            };
        }
    }
    ObjectiveCoeffs {
        pairs,
        supply: supply_unit_cost,
        ss_penalty,
        ss_cap,
        terminal_credit,
        setup: (0..model.maker_count()).map(|m| model.setup_cost(m)).collect(),
        backlog: (0..n).map(|p| backlog_penalty(model, cfg, p)).collect(),
        weights: CostWeights::default(),
    }
}

/// Objective coefficients of the base columns, plus each pair's terminal-inventory credit per
/// unit. In `legacy_openscm_parity` mode the credit is netted into the last week's `I` cost
/// (all ending stock is valued); otherwise it goes to a capped column (see
/// [`add_terminal_value_vars`]).
pub(super) fn build_objective(model: &LpModel, cfg: &SolverConfig, base_vars: usize) -> (Vec<f64>, Vec<f64>) {
    let t_len = model.t_len;
    let mut c = vec![0.0; base_vars];
    let k = objective_coeffs(model, cfg);

    for (p, pair) in model.all_pairs.iter().enumerate() {
        let pc = k.pairs[p];
        for t in 0..t_len {
            c[var_idx(p, t, SLOT_I, t_len)] = holding_coeff(model.options[p].holding_cost_basis, pc.hc, t, t_len);
            let shortage = k.shortage(model, cfg, p, t);
            if model.backorder_pairs.contains(&p) {
                c[var_idx(p, t, SLOT_U, t_len)] = k.backlog[p]
                    + if t == t_len - 1 { shortage } else { 0.0 };
            } else {
                c[var_idx(p, t, SLOT_U, t_len)] = shortage;
            }
            c[var_idx(p, t, SLOT_E, t_len)] = pc.procure;
            c[var_idx(p, t, SLOT_SS, t_len)] = k.ss_penalty[p];
            if pair.can_produce {
                c[var_idx(p, t, SLOT_P, t_len)] = pc.prod;
            }
            if pair.can_replenish {
                c[var_idx(p, t, SLOT_R, t_len)] = pc.replen;
            }
        }
        if cfg.legacy_openscm_parity {
            c[var_idx(p, t_len - 1, SLOT_I, t_len)] -= k.terminal_credit[p];
        }
    }

    (c, k.terminal_credit)
}

/// Cost of one unit in stock at the end of week `t`. On the average basis it counts half in this week
/// and half in the next one, so the last week carries half (the opening stock is a constant).
fn holding_coeff(basis: HoldingCostBasis, hc: f64, t: usize, t_len: usize) -> f64 {
    match basis {
        HoldingCostBasis::Average if t + 1 == t_len => 0.5 * hc,
        _ => hc,
    }
}

/// Terminal inventory valuation capped at the last week's safety-stock target: a column
/// `V <= target`, `V - I[T-1] <= 0` carries the credit, so only stock up to the target is worth
/// anything. Without the cap the credit (which includes upstream transport cost) rewards pushing
/// surplus stock downstream at the end of the horizon.
pub(super) fn add_terminal_value_vars(model: &LpModel, credit: &[f64], lp: &mut FormulatedLp) {
    let t_len = model.t_len;
    for (p, &credit) in credit.iter().enumerate() {
        let cap = model.target_inv[p][t_len - 1];
        if credit <= 0.0 || cap <= 0.0 {
            continue;
        }
        let v = lp.add_col(cap, -credit);
        lp.terminal_cols.push((p, v));
        lp.add_ub_row(vec![(v, 1.0), (var_idx(p, t_len - 1, SLOT_I, t_len), -1.0)], 0.0);
    }
}

/// `D`: distance of production and arrivals from the previous plan, at `lam` per unit.
pub(super) fn add_plan_stability_vars(model: &LpModel, lam: f64, lp: &mut FormulatedLp) {
    let n = model.n;
    let t_len = model.t_len;
    let d_base = lp.add_block(n * t_len * 2);
    lp.stability_base = Some(d_base);

    for (p, pair) in model.all_pairs.iter().enumerate() {
        for t in 0..t_len {
            let row = model.fact(p, t);
            let d_p = d_base + p * t_len + t;
            let d_r = d_base + n * t_len + p * t_len + t;
            if pair.can_produce {
                lp.c[d_p] = lam;
                let prev = row.map(|r| r.production_qty as f64).unwrap_or(0.0);
                let x_var = var_idx(p, t, SLOT_P, t_len);
                lp.add_ub_row(vec![(x_var, 1.0), (d_p, -1.0)], prev);
                lp.add_ub_row(vec![(x_var, -1.0), (d_p, -1.0)], -prev);
            } else {
                lp.bounds[d_p] = (0.0, 0.0);
            }
            if pair.can_replenish {
                lp.c[d_r] = lam;
                let prev = row.map(|r| r.replenishment_qty as f64).unwrap_or(0.0);
                let x_var = var_idx(p, t, SLOT_R, t_len);
                lp.add_ub_row(vec![(x_var, 1.0), (d_r, -1.0)], prev);
                lp.add_ub_row(vec![(x_var, -1.0), (d_r, -1.0)], -prev);
            } else {
                lp.bounds[d_r] = (0.0, 0.0);
            }
        }
    }
}
