//! The items of `cost_summary`: one list for their names, their totals and their weights.
//!
//! To add an item, add a field to [`CostBreakdown`], a line here, and a label in `src/ui/summary.js`.
//! A field without a line does not compile; a line without a label fails a test.

use crate::schema::{CostBreakdown, CostWeights};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CostGroup {
    /// Part of `operating_total`.
    Operating,
    /// Part of `penalty_total`.
    Penalty,
    /// Only part of `total`.
    InventoryValue,
}

pub struct CostItem {
    pub name: &'static str,
    pub group: CostGroup,
    /// Multiplier that `config.cost_weights` puts on the item in the objective.
    pub weight: fn(&CostWeights) -> f64,
    pub get: fn(&CostBreakdown) -> f64,
    pub get_mut: fn(&mut CostBreakdown) -> &mut f64,
}

macro_rules! cost_items {
    ($($name:ident: $group:ident * $weight:expr;)*) => {
        /// Each item under its own name.
        #[allow(non_upper_case_globals)]
        pub mod item {
            use super::*;
            $(pub static $name: CostItem = CostItem {
                name: stringify!($name),
                group: CostGroup::$group,
                weight: $weight,
                get: |b| b.$name,
                get_mut: |b| &mut b.$name,
            };)*
        }

        /// In the order in which the items are added up.
        pub static COST_ITEMS: &[&CostItem] = &[$(&item::$name),*];

        /// Fails to compile when a field of `CostBreakdown` is missing in the list.
        #[allow(dead_code)]
        fn every_field_is_listed(b: CostBreakdown) {
            let CostBreakdown { total: _, operating_total: _, penalty_total: _, $($name: _),* } = b;
        }
    };
}

/// Not part of `config.cost_weights`.
const UNWEIGHTED: fn(&CostWeights) -> f64 = |_| 1.0;

cost_items! {
    production: Operating * |w| w.production;
    alternate_line: Operating * |w| w.production;
    overtime: Operating * |w| w.production;
    setup: Operating * |w| w.setup;
    procurement: Operating * |w| w.procurement;
    procurement_fixed: Operating * |w| w.procurement;
    transport: Operating * |w| w.transport;
    transport_fixed: Operating * |w| w.transport;
    handling: Operating * |w| w.transport;
    holding: Operating * |w| w.holding;
    storage_overflow: Operating * |w| w.holding;
    shortage_penalty: Penalty * |w| w.shortage;
    backlog_penalty: Penalty * |w| w.backlog;
    safety_stock_penalty: Penalty * |w| w.safety_stock;
    min_usage_penalty: Penalty * UNWEIGHTED;
    excess_inventory_penalty: Penalty * UNWEIGHTED;
    shelf_life_penalty: Penalty * UNWEIGHTED;
    fixed_demand_penalty: Penalty * UNWEIGHTED;
    quota_penalty: Penalty * UNWEIGHTED;
    plan_stability_penalty: Penalty * UNWEIGHTED;
    terminal_inventory_credit: InventoryValue * UNWEIGHTED;
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

impl CostBreakdown {
    /// Sum of the items of `group`.
    pub fn sum(&self, group: CostGroup) -> f64 {
        COST_ITEMS.iter().filter(|i| i.group == group).map(|i| (i.get)(self)).sum()
    }

    /// Round every item and add up the rounded items, so the reported parts always sum to the totals.
    pub(crate) fn finish(mut self) -> Self {
        for item in COST_ITEMS {
            let v = (item.get_mut)(&mut self);
            *v = round2(*v) + 0.0; // no "-0.0" in the output
        }
        self.operating_total = round2(self.sum(CostGroup::Operating));
        self.penalty_total = round2(self.sum(CostGroup::Penalty));
        self.total = round2(self.operating_total + self.penalty_total + self.sum(CostGroup::InventoryValue));
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_item_counts_in_the_totals_once() {
        for item in COST_ITEMS {
            let mut b = CostBreakdown::default();
            *(item.get_mut)(&mut b) = 2.5;
            let b = b.finish();
            let expected = match item.group {
                CostGroup::Operating => (2.5, 2.5, 0.0),
                CostGroup::Penalty => (2.5, 0.0, 2.5),
                CostGroup::InventoryValue => (2.5, 0.0, 0.0),
            };
            assert_eq!((b.total, b.operating_total, b.penalty_total), expected, "{}", item.name);
        }
    }

    /// The cost table of the page and the data dictionary name every item.
    #[test]
    fn every_item_has_a_label() {
        let page = include_str!("ui/summary.js");
        let doc = include_str!("../docs/data_dictionary.md");
        for item in COST_ITEMS {
            assert!(page.contains(&format!("['{}', '", item.name)), "{} has no label in ui/summary.js", item.name);
            assert!(doc.contains(&format!("`{}`", item.name)), "{} is not in the data dictionary", item.name);
        }
    }
}
