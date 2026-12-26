//! Further recipes (`recipes`) of an item besides the one in the rows of `bom` without a `recipe_id`.
//!
//! `P` stays the total production of the item; the quantity of each further recipe is a column of its own that
//! counts towards it. Whatever is planned per recipe is addressed by a *maker*: `0..n` is the standard recipe of
//! that pair, `n..` the further recipes in the order of [`Recipes::list`].

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

use chrono::NaiveDate;

use crate::lookups::{normalize_yield_rate, round_down_to_lot};
use crate::schema::{OptimizeRequestPayload, OptimizerError, RecipeRow, SolverConfig};

use super::carryover::carried_items;
use super::cost::{bom_factor, compute_pair_cost};
use super::discrete::is_milp;
use super::lp::FormulatedLp;
use super::options::is_manual;
use super::{var_idx, LpModel, SLOT_P, V_SLOTS};

/// `(parent, quantity per unit, production lead time)`.
type BomConsumer = (usize, f64, i64);

#[derive(Debug, Clone)]
pub struct Recipe {
    pub p: usize,
    pub id: String,
    /// Line it runs on (that of the standard recipe if it names none).
    pub line: Option<String>,
    /// `(minimum, lot size)` per week with production.
    lots: (i64, i64),
    /// Most units per week, in whole lots.
    max: Option<f64>,
    /// Cost per unit without components, if it differs from the standard recipe.
    cost: Option<f64>,
    /// See [`LpModel::recipe_extra`].
    extra: f64,
    setup_cost: f64,
    setup_time: f64,
    /// Per completion week: the recipe and one of its BOM rows are valid when the production starts.
    valid: Vec<bool>,
    /// Hours per good unit and completion week, if there is a rate.
    hours: Vec<Option<f64>>,
    /// Part of the firm production per completion week.
    firm: HashMap<usize, i64>,
}

/// A component of a recipe.
#[derive(Debug, Clone)]
struct Draw {
    maker: usize,
    /// Per unit and completion week; 0 where the BOM row is not valid.
    qty: Vec<f64>,
    /// Per production run (MILP).
    fixed: f64,
}

#[derive(Debug, Clone, Default)]
pub struct Recipes {
    pub list: Vec<Recipe>,
    /// Pair -> its makers from `n` on.
    of_pair: HashMap<usize, Vec<usize>>,
    /// Component -> what recipes take of it.
    draws: HashMap<usize, Vec<Draw>>,
}

/// `recipe_id` of a `bom` row, unless it belongs to the standard recipe.
pub fn recipe_of(id: &Option<String>) -> Option<&str> {
    id.as_deref().map(str::trim).filter(|id| !id.is_empty())
}

fn day(d: &Option<String>) -> Option<&str> {
    d.as_deref().map(str::trim).filter(|d| !d.is_empty())
}

fn date(d: &str) -> Option<NaiveDate> {
    NaiveDate::parse_from_str(&d.chars().take(10).collect::<String>(), "%Y-%m-%d").ok()
}

pub fn validate(req: &OptimizeRequestPayload) -> Result<(), OptimizerError> {
    let err = |m: String| Err(OptimizerError::InvalidInput(m));
    let named: HashSet<(&str, &str, &str)> = req
        .bom
        .iter()
        .filter_map(|b| Some((b.target_location.as_str(), b.parent_sku.as_str(), recipe_of(&b.recipe_id)?)))
        .collect();
    if req.recipes.is_empty() && named.is_empty() && req.firm_recipe_production.is_empty() {
        return Ok(());
    }
    if req.config.legacy_openscm_parity {
        return err("legacy_openscm_parity では、追加の製法（recipes、bom.recipe_id、firm_recipe_production）を使えません。".into());
    }
    let standard: HashSet<(&str, &str)> = req
        .bom
        .iter()
        .filter(|b| recipe_of(&b.recipe_id).is_none())
        .map(|b| (b.target_location.as_str(), b.parent_sku.as_str()))
        .collect();
    let lines: HashSet<(&str, &str)> = req.lines.iter().map(|l| (l.location.as_str(), l.line_id.as_str())).collect();
    let carried_lines: HashSet<(&str, &str)> = req
        .lines
        .iter()
        .filter(|l| l.setup_carryover && is_milp(req))
        .map(|l| (l.location.as_str(), l.line_id.as_str()))
        .collect();
    let carried = carried_items(req);
    let mut known: HashSet<(&str, &str, &str)> = HashSet::new();
    for r in &req.recipes {
        let (item, id) = ((r.location.as_str(), r.sku.as_str()), r.recipe_id.trim());
        let at = format!("{}/{}、製法 {id}", r.location, r.sku);
        if id.is_empty() {
            return err(format!("recipes には recipe_id が必要です（{}/{}）。", r.location, r.sku));
        }
        if !known.insert((item.0, item.1, id)) {
            return err(format!("recipes に同じ製法の行が2つ以上あります（{at}）。"));
        }
        check_numbers(r, &at)?;
        for d in [day(&r.valid_from), day(&r.valid_to)].into_iter().flatten() {
            if date(d).is_none() {
                return err(format!("recipes の日付は YYYY-MM-DD で指定してください（{at}: {d}）。"));
            }
        }
        if !named.contains(&(item.0, item.1, id)) {
            return err(format!("recipes の製法に部材がありません。bom に同じ recipe_id の行を加えてください（{at}）。"));
        }
        if !standard.contains(&item) {
            return err(format!("標準の製法（recipe_id のない bom の行）がない品目に、追加の製法は使えません（{at}）。"));
        }
        let line = day(&r.line_id);
        if let Some(line) = line.filter(|&line| !lines.contains(&(item.0, line))) {
            return err(format!("recipes の line_id が lines にありません（{at}、ライン {line}）。"));
        }
        if carried.contains(&item) || line.is_some_and(|line| carried_lines.contains(&(item.0, line))) {
            return err(format!("段取りを引き継ぐライン（lines.setup_carryover）は、追加の製法と併用できません（{at}）。"));
        }
    }
    let mut unknown: Vec<_> = named.difference(&known).collect();
    unknown.sort_unstable();
    if let Some((loc, sku, id)) = unknown.first() {
        return err(format!("bom の recipe_id に対応する recipes の行がありません（{loc}/{sku}、製法 {id}）。"));
    }
    for b in req.bom.iter().filter(|b| recipe_of(&b.recipe_id).is_some()) {
        if let Some(d) = [day(&b.valid_from), day(&b.valid_to)].into_iter().flatten().find(|d| date(d).is_none()) {
            return err(format!("bom の日付は YYYY-MM-DD で指定してください（{}/{}: {d}）。", b.target_location, b.parent_sku));
        }
    }
    for f in &req.firm_recipe_production {
        let id = f.recipe_id.trim();
        if !known.contains(&(f.location.as_str(), f.sku.as_str(), id)) {
            return err(format!("firm_recipe_production の製法が recipes にありません（{}/{}、製法 {id}）。", f.location, f.sku));
        }
        if f.qty < 0 {
            return err(format!("firm_recipe_production の qty には 0 以上の値を指定してください（{}/{}、製法 {id}）。", f.location, f.sku));
        }
    }
    Ok(())
}

fn check_numbers(r: &RecipeRow, at: &str) -> Result<(), OptimizerError> {
    let err = |m: String| Err(OptimizerError::InvalidInput(m));
    if r.rate_per_hour.is_some_and(|v| !v.is_finite() || v <= 0.0) {
        return err(format!("recipes の rate_per_hour には 0 より大きい値を指定してください（{at}）。"));
    }
    if r.yield_rate.is_some_and(|v| !(v > 0.0 && v <= 1.0)) {
        return err(format!("recipes の yield_rate には 0 より大きく 1 以下の値を指定してください（{at}）。"));
    }
    if [r.variable_manufacturing_cost, r.setup_cost, r.setup_time_hours].into_iter().flatten().any(|v| !v.is_finite() || v < 0.0) {
        return err(format!("recipes の費用と段取り時間には 0 以上の値を指定してください（{at}）。"));
    }
    if [r.min_production_qty, r.production_lot_size, r.max_production_qty].into_iter().flatten().any(|v| v < 0) {
        return err(format!("recipes の数量には 0 以上の値を指定してください（{at}）。"));
    }
    Ok(())
}

/// Resolve `recipes`. Needs the pairs, the dated rates of the standard recipe and the firm cells.
pub(super) fn apply(model: &mut LpModel, req: &OptimizeRequestPayload) -> Result<(), OptimizerError> {
    let mut out = Recipes::default();
    for r in &req.recipes {
        let key = (r.location.clone(), r.sku.clone());
        let Some(&p) = model.pair_idx_map.get(&key).filter(|&&p| model.all_pairs[p].can_produce) else { continue };
        let maker = model.n + out.list.len();
        let recipe = resolve(model, req, r, p, maker, &mut out.draws)?;
        out.of_pair.entry(p).or_default().push(maker);
        out.list.push(recipe);
    }
    model.recipes = out;
    check_firm(model)
}

fn resolve(
    model: &LpModel,
    req: &OptimizeRequestPayload,
    r: &RecipeRow,
    p: usize,
    maker: usize,
    draws: &mut HashMap<usize, Vec<Draw>>,
) -> Result<Recipe, OptimizerError> {
    let key = model.key(p);
    let id = r.recipe_id.trim();
    // Without a cost of the item, the standard recipe has the default production cost on top of its own.
    let has_cost = model.lookups.cost_map.contains_key(&key) || model.value_added_map.contains_key(&key);
    let default_cost = if has_cost { 0.0 } else { req.config.production_cost };
    let cost = r.variable_manufacturing_cost.map(|own| own + default_cost);
    let general_yield = model.lookups.yield_map.get(&key).copied().unwrap_or(1.0);
    let standard_yield = |t: usize| general_yield / model.yield_factor(p, t);
    let own_yield = |t: usize| r.yield_rate.map_or_else(|| standard_yield(t), |y| normalize_yield_rate(Some(y)));
    let starts: Vec<Option<NaiveDate>> =
        (0..model.t_len).map(|t| date(&model.weeks[model.production_start(p, t).max(0) as usize])).collect();
    let covers = |from: Option<&str>, to: Option<&str>, t: usize| {
        from.and_then(date).is_none_or(|from| Some(from) <= starts[t]) && to.and_then(date).is_none_or(|to| starts[t] <= Some(to))
    };

    let mut has_bom = vec![false; model.t_len];
    for b in &model.lookups.recipe_bom {
        if (&b.row.target_location, &b.row.parent_sku, b.recipe_id.as_str()) != (&key.0, &key.1, id) {
            continue;
        }
        let row_valid: Vec<bool> = (0..model.t_len).map(|t| covers(day(&b.row.valid_from), day(&b.row.valid_to), t)).collect();
        has_bom.iter_mut().zip(&row_valid).for_each(|(h, v)| *h |= v);
        let Some(&child) = model.pair_idx_map.get(&(b.row.source_location.clone(), b.row.child_sku.clone())) else { continue };
        let qty = |t: usize| if row_valid[t] { bom_factor(b.row.quantity, b.row.scrap_rate, own_yield(t)) } else { 0.0 };
        draws.entry(child).or_default().push(Draw {
            maker,
            qty: (0..model.t_len).map(qty).collect(),
            fixed: if is_milp(req) { b.row.fixed_quantity } else { 0.0 },
        });
    }

    let hours = |t: usize| match r.rate_per_hour {
        Some(rate) => Some(1.0 / (rate * own_yield(t))),
        None if r.yield_rate.is_none() => model.hours_per_unit(p, t),
        None => model.hours_per_unit(p, t).map(|h| h * standard_yield(t) / own_yield(t)),
    };
    let (item_min, item_lot) = model.lookups.production_lot_map.get(&key).copied().unwrap_or((0, 1));
    let with_lots = model.options[p].lots;
    let lots = if with_lots {
        (item_min.max(r.min_production_qty.unwrap_or(0)), r.production_lot_size.unwrap_or(item_lot).max(1))
    } else {
        (0, 1)
    };
    let max = r.max_production_qty.filter(|_| with_lots);
    if max.is_some_and(|max| max > 0 && max < lots.0.max(lots.1)) {
        return Err(OptimizerError::InvalidInput(format!(
            "recipes の max_production_qty が最小生産量またはロットサイズより小さいため、生産できません（{}/{}、製法 {id}）。",
            r.location, r.sku
        )));
    }
    let auto = !is_manual(r.usage);
    let mut firm = HashMap::new();
    for f in &req.firm_recipe_production {
        if (&f.location, &f.sku, f.recipe_id.trim()) == (&r.location, &r.sku, id) {
            if let Some(t) = model.weeks.iter().position(|w| *w == f.week_start).filter(|&t| model.protected_p.contains(&(p, t))) {
                *firm.entry(t).or_insert(0) += f.qty;
            }
        }
    }
    Ok(Recipe {
        p,
        id: id.to_string(),
        line: day(&r.line_id).map(str::to_string).or_else(|| model.lookups.sku_to_line.get(&key).cloned()),
        lots,
        max: max.map(|max| round_down_to_lot(max as f64, lots.0, lots.1, 0.0) as f64),
        cost,
        extra: cost.map_or(0.0, |own| own - compute_pair_cost(model, p, &req.config, 0).prod),
        setup_cost: r.setup_cost.unwrap_or_else(|| model.setup_cost(p)),
        setup_time: r.setup_time_hours.unwrap_or_else(|| model.setup_time(p)),
        valid: (0..model.t_len).map(|t| auto && has_bom[t] && covers(day(&r.valid_from), day(&r.valid_to), t)).collect(),
        hours: (0..model.t_len).map(hours).collect(),
        firm,
    })
}

/// The firm parts of an item cannot add up to more than its firm production.
fn check_firm(model: &LpModel) -> Result<(), OptimizerError> {
    for (&p, makers) in &model.recipes.of_pair {
        for t in 0..model.t_len {
            let firm: i64 = makers.iter().map(|&m| model.recipe_firm(m, t)).sum();
            let total = model.fact(p, t).map_or(0, |r| r.production_qty);
            if firm > total {
                let pair = &model.all_pairs[p];
                return Err(OptimizerError::InvalidInput(format!(
                    "firm_recipe_production の合計 {firm} が確定した生産数 {total} を超えています（{}/{} {}）。",
                    pair.location, pair.sku, model.weeks[t]
                )));
            }
        }
    }
    Ok(())
}

impl LpModel {
    /// Pairs and further recipes together.
    pub fn maker_count(&self) -> usize {
        self.n + self.recipes.list.len()
    }

    /// The pair that maker `m` makes.
    pub fn maker_pair(&self, m: usize) -> usize {
        if m < self.n { m } else { self.recipes.list[m - self.n].p }
    }

    /// The further recipe behind maker `m`.
    pub fn recipe(&self, m: usize) -> Option<&Recipe> {
        self.recipes.list.get(m.checked_sub(self.n)?)
    }

    /// Makers of the further recipes of `p`.
    pub fn recipes_of(&self, p: usize) -> &[usize] {
        self.recipes.of_pair.get(&p).map_or(&[], Vec::as_slice)
    }

    /// All makers of `p`, the standard recipe first.
    pub fn makers(&self, p: usize) -> impl Iterator<Item = usize> + '_ {
        std::iter::once(p).chain(self.recipes_of(p).iter().copied())
    }

    /// Makers of everything that is made: the pairs, then the further recipes.
    pub fn all_makers(&self) -> impl Iterator<Item = usize> + '_ {
        (0..self.maker_count()).filter(|&m| self.all_pairs[self.maker_pair(m)].can_produce)
    }

    /// Line that maker `m` runs on.
    pub fn maker_line(&self, m: usize) -> Option<&String> {
        match self.recipe(m) {
            Some(r) => r.line.as_ref(),
            None => self.lookups.sku_to_line.get(&self.key(m)),
        }
    }

    /// Production of maker `m` in week `t` keeps the quantity in `facts`.
    pub fn production_is_firm(&self, m: usize, t: usize) -> bool {
        self.protected_p.contains(&(self.maker_pair(m), t))
    }

    /// Firm quantity of a further recipe.
    pub fn recipe_firm(&self, m: usize, t: usize) -> i64 {
        self.recipe(m).and_then(|r| r.firm.get(&t)).copied().unwrap_or(0)
    }

    /// Quantity of maker `m` in `facts`.
    pub fn firm_made(&self, m: usize, t: usize) -> i64 {
        if m >= self.n {
            return self.recipe_firm(m, t);
        }
        let others: i64 = self.recipes_of(m).iter().map(|&r| self.recipe_firm(r, t)).sum();
        self.fact(m, t).map_or(0, |r| r.production_qty) - others
    }

    /// Maker `m` cannot finish anything in week `t`.
    pub fn maker_blocked(&self, m: usize, t: usize) -> bool {
        let valid = match self.recipe(m) {
            Some(r) => r.valid[t],
            None => !self.without_bom.contains(&(m, t)),
        };
        !valid || self.start_blocked(self.maker_pair(m), t)
    }

    /// Column of what a further recipe makes; they follow the base columns.
    pub fn recipe_col(&self, m: usize, t: usize) -> usize {
        self.n * self.t_len * V_SLOTS + (m - self.n) * self.t_len + t
    }

    /// Cost of one unit of maker `m` above that of the standard recipe, without components; negative if it is
    /// cheaper.
    pub fn recipe_extra(&self, m: usize) -> f64 {
        self.recipe(m).map_or(0.0, |r| r.extra)
    }

    /// What maker `m` makes, in columns: the standard recipe makes the total less the others.
    pub fn maker_terms(&self, m: usize, t: usize) -> Vec<(usize, f64)> {
        if m >= self.n {
            return vec![(self.recipe_col(m, t), 1.0)];
        }
        let mut terms = vec![(var_idx(m, t, SLOT_P, self.t_len), 1.0)];
        terms.extend(self.recipes_of(m).iter().map(|&r| (self.recipe_col(r, t), -1.0)));
        terms
    }

    /// Quantity of maker `m` in the solver's solution, without noise.
    pub fn maker_value(&self, x: &[f64], m: usize, t: usize) -> f64 {
        self.plan_value(self.maker_terms(m, t).into_iter().map(|(col, v)| v * x[col]).sum())
    }

    /// `(moq, lot_size)` of maker `m` as in the masters.
    pub fn master_lots(&self, m: usize) -> (i64, i64) {
        match self.recipe(m) {
            Some(r) => r.lots,
            None => self.lookups.production_lot_map.get(&self.key(m)).copied().unwrap_or((0, 1)),
        }
    }

    pub(super) fn recipe_hours(&self, m: usize, t: usize) -> Option<Option<f64>> {
        self.recipe(m).map(|r| r.hours[t])
    }

    /// Cost of one production run of maker `m` (0 when not set).
    pub fn setup_cost(&self, m: usize) -> f64 {
        match self.recipe(m) {
            Some(r) => r.setup_cost,
            None => self.lookups.setup_cost_map.get(&self.key(m)).copied().unwrap_or(0.0).max(0.0),
        }
    }

    /// Hours that a production run of maker `m` takes from its line.
    pub fn setup_time(&self, m: usize) -> f64 {
        match self.recipe(m) {
            Some(r) => r.setup_time,
            None => self.lookups.setup_time_map.get(&self.key(m)).copied().unwrap_or(0.0),
        }
    }

    /// What further recipes take of component `p` in week `t`, see [`LpModel::bom_draws`].
    pub(super) fn recipe_draws(&self, p: usize, t: usize, per_run: bool) -> Vec<(usize, usize, f64)> {
        let mut out = Vec::new();
        for d in self.recipes.draws.get(&p).into_iter().flatten() {
            let parent = self.maker_pair(d.maker);
            let lt = self.lookups.prod_lt_map.get(&self.key(parent)).copied().unwrap_or(0);
            for tp in self.completions_drawn(parent, lt, t) {
                let qty = match per_run {
                    false => d.qty[tp],
                    true if d.qty[tp] > 0.0 && tp < self.discrete.setups => d.fixed,
                    true => 0.0,
                };
                if qty > 0.0 {
                    out.push((d.maker, tp, qty));
                }
            }
        }
        out
    }

    /// `(maker, most per unit, per run)` of the further recipes that use component `p`.
    pub fn recipe_uses(&self, p: usize) -> impl Iterator<Item = (usize, f64, f64)> + '_ {
        let uses = self.recipes.draws.get(&p).into_iter().flatten();
        uses.map(|d| (d.maker, d.qty.iter().copied().fold(0.0, f64::max), d.fixed))
    }

    /// A production run of the further recipe `m` takes a fixed quantity of some component.
    pub fn recipe_run_material(&self, m: usize) -> bool {
        self.recipes.draws.values().flatten().any(|d| d.maker == m && d.fixed > 0.0)
    }

    /// `bom_consumers` with the components of the further recipes, for the order of the pairs.
    pub fn all_bom_consumers(&self) -> Cow<'_, HashMap<usize, Vec<BomConsumer>>> {
        if self.recipes.list.is_empty() {
            return Cow::Borrowed(&self.bom_consumers);
        }
        let mut all = self.bom_consumers.clone();
        for (&child, draws) in &self.recipes.draws {
            all.entry(child).or_default().extend(draws.iter().map(|d| (self.maker_pair(d.maker), 0.0, 0)));
        }
        Cow::Owned(all)
    }

    /// Unit cost of the further recipes of `p` with their components at `value`, given the production cost of the
    /// standard recipe; both weighted. `None` for one that can never be used.
    pub(super) fn recipe_unit_costs<'a>(&'a self, p: usize, standard: f64, weight: f64, value: &'a [f64]) -> impl Iterator<Item = f64> + 'a {
        self.recipes_of(p).iter().filter_map(move |&m| {
            let t = (0..self.t_len).find(|&t| !self.maker_blocked(m, t))?;
            let of = |(&child, draws): (&usize, &Vec<Draw>)| -> f64 {
                value[child] * draws.iter().filter(|d| d.maker == m).map(|d| d.qty[t]).sum::<f64>()
            };
            let material: f64 = self.recipes.draws.iter().map(of).sum();
            Some(self.recipe(m)?.cost.map_or(standard, |c| weight * c) + material)
        })
    }
}

/// The columns of the further recipes, right after the base columns.
pub(super) fn add_columns(model: &LpModel, cfg: &SolverConfig, lp: &mut FormulatedLp) {
    lp.add_block(model.recipes.list.len() * model.t_len);
    for m in model.n..model.maker_count() {
        let cost = cfg.cost_weights.production * model.recipe_extra(m);
        for t in 0..model.t_len {
            let col = model.recipe_col(m, t);
            lp.c[col] = cost;
            lp.bounds[col] = if model.production_is_firm(m, t) {
                let firm = model.recipe_firm(m, t) as f64;
                (firm, firm)
            } else if model.maker_blocked(m, t) {
                (0.0, 0.0)
            } else {
                (0.0, model.recipe(m).and_then(|r| r.max).unwrap_or(f64::INFINITY))
            };
        }
    }
}

/// The recipes and the alternate lines of an item make no more than its total; without the standard recipe they
/// make all of it.
pub(super) fn add_rows(model: &LpModel, lp: &mut FormulatedLp) {
    let mut pairs: Vec<usize> = model.recipes.of_pair.keys().copied().collect();
    pairs.sort_unstable();
    for p in pairs {
        for t in 0..model.t_len {
            if model.production_is_firm(p, t) || model.production_blocked(p, t) {
                continue;
            }
            let mut terms: Vec<(usize, f64)> = model.maker_terms(p, t).into_iter().map(|(col, v)| (col, -v)).collect();
            if model.maker_blocked(p, t) {
                lp.add_eq_row(terms, 0.0);
                continue;
            }
            let edges = model.alt_line_edges.iter().enumerate().filter(|(_, e)| e.p == p);
            terms.extend(lp.pa_base.into_iter().flat_map(|base| edges.clone().map(move |(e, _)| (base + e * model.t_len + t, 1.0))));
            lp.add_ub_row(terms, 0.0);
        }
    }
}

/// `terms` with one entry per column.
pub(super) fn merged(mut terms: Vec<(usize, f64)>) -> Vec<(usize, f64)> {
    let mut out: Vec<(usize, f64)> = Vec::with_capacity(terms.len());
    for (col, v) in terms.drain(..) {
        match out.iter_mut().find(|o| o.0 == col) {
            Some(o) => o.1 += v,
            None => out.push((col, v)),
        }
    }
    out.retain(|t| t.1 != 0.0);
    out
}
