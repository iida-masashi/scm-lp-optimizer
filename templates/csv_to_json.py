#!/usr/bin/env python3
"""Convert a directory of CSV master and transaction templates into an OptimizeRequestPayload JSON."""

from __future__ import annotations

import argparse
import csv
import json
from pathlib import Path
from typing import Any


def parse_opt_float(val: str | None) -> float | None:
    if val is None or val.strip() == "":
        return None
    return float(val.strip())


def parse_opt_int(val: str | None) -> int | None:
    if val is None or val.strip() == "":
        return None
    return int(float(val.strip()))


def parse_opt_bool(val: str | None) -> bool | None:
    if val is None or val.strip() == "":
        return None
    s = val.strip().lower()
    if s in ("true", "1", "yes", "y"):
        return True
    if s in ("false", "0", "no", "n"):
        return False
    return None


def parse_opt_str(val: str | None) -> str | None:
    return (val or "").strip() or None


def read_csv_rows(path: Path) -> list[dict[str, str]]:
    if not path.exists():
        return []
    with path.open("r", encoding="utf-8-sig", newline="") as f:
        reader = csv.DictReader(f)
        return [row for row in reader if any(v.strip() for v in row.values() if v)]


def build_payload(csv_dir: Path) -> dict[str, Any]:
    config_path = csv_dir / "config.json"
    config = (
        json.loads(config_path.read_text(encoding="utf-8"))
        if config_path.exists()
        else {}
    )

    facts = []
    for r in read_csv_rows(csv_dir / "facts.csv"):
        facts.append(
            {
                "location": r["location"].strip(),
                "sku": r["sku"].strip(),
                "week_start": r["week_start"].strip(),
                "sales_qty": parse_opt_float(r.get("sales_qty")) or 0.0,
                "dependent_demand_qty": parse_opt_float(r.get("dependent_demand_qty")) or 0.0,
                "production_qty": parse_opt_int(r.get("production_qty")) or 0,
                "replenishment_qty": parse_opt_int(r.get("replenishment_qty")) or 0,
                "order_release_qty": parse_opt_int(r.get("order_release_qty")),
                "safety_stock_weeks": parse_opt_float(r.get("safety_stock_weeks")),
                "production_fence_weeks": parse_opt_int(r.get("production_fence_weeks")),
                "replenishment_fence_weeks": parse_opt_int(r.get("replenishment_fence_weeks")),
                "unit_price": parse_opt_float(r.get("unit_price")),
                "is_fixed": bool(parse_opt_bool(r.get("is_fixed"))),
            }
        )

    lines = []
    for r in read_csv_rows(csv_dir / "lines.csv"):
        lines.append(
            {
                "location": r["location"].strip(),
                "line_id": r["line_id"].strip(),
                "max_capacity": float(r["max_capacity"].strip()),
                "available_hours_per_week": parse_opt_float(r.get("available_hours_per_week")),
                "overtime_cost": parse_opt_float(r.get("overtime_cost")),
                "max_overtime": parse_opt_float(r.get("max_overtime")),
                "min_usage": parse_opt_float(r.get("min_usage")),
                "min_usage_penalty": parse_opt_float(r.get("min_usage_penalty")),
                "setup_carryover": bool(parse_opt_bool(r.get("setup_carryover"))),
                "setup_item": (r.get("setup_item") or "").strip() or None,
            }
        )

    bom = []
    for r in read_csv_rows(csv_dir / "bom.csv"):
        line_id = r.get("line_id", "").strip()
        bom.append(
            {
                "target_location": r["target_location"].strip(),
                "parent_sku": r["parent_sku"].strip(),
                "child_sku": r["child_sku"].strip(),
                "quantity": float(r["quantity"].strip()),
                "fixed_quantity": parse_opt_float(r.get("fixed_quantity")),
                "line_id": line_id if line_id else None,
                "rate_per_hour": parse_opt_float(r.get("rate_per_hour")),
                "yield_rate": parse_opt_float(r.get("yield_rate")),
                "scrap_rate": parse_opt_float(r.get("scrap_rate")),
                "valid_from": (r.get("valid_from") or "").strip() or None,
                "valid_to": (r.get("valid_to") or "").strip() or None,
                "recipe_id": parse_opt_str(r.get("recipe_id")),
            }
        )

    recipes = [
        {
            "location": r["location"].strip(),
            "sku": r["sku"].strip(),
            "recipe_id": r["recipe_id"].strip(),
            "line_id": parse_opt_str(r.get("line_id")),
            "rate_per_hour": parse_opt_float(r.get("rate_per_hour")),
            "yield_rate": parse_opt_float(r.get("yield_rate")),
            "variable_manufacturing_cost": parse_opt_float(r.get("variable_manufacturing_cost")),
            "setup_cost": parse_opt_float(r.get("setup_cost")),
            "setup_time_hours": parse_opt_float(r.get("setup_time_hours")),
            "min_production_qty": parse_opt_int(r.get("min_production_qty")),
            "production_lot_size": parse_opt_int(r.get("production_lot_size")),
            "max_production_qty": parse_opt_int(r.get("max_production_qty")),
            "valid_from": parse_opt_str(r.get("valid_from")),
            "valid_to": parse_opt_str(r.get("valid_to")),
            "usage": parse_opt_str(r.get("usage")),
        }
        for r in read_csv_rows(csv_dir / "recipes.csv")
    ]
    firm_recipe_production = [
        {
            "location": r["location"].strip(),
            "sku": r["sku"].strip(),
            "recipe_id": r["recipe_id"].strip(),
            "week_start": r["week_start"].strip(),
            "qty": parse_opt_int(r["qty"]) or 0,
        }
        for r in read_csv_rows(csv_dir / "firm_recipe_production.csv")
    ]

    transport_routes = []
    for r in read_csv_rows(csv_dir / "transport_routes.csv"):
        transport_routes.append(
            {
                "from_location": r["from_location"].strip(),
                "to_location": r["to_location"].strip(),
                "sku": r["sku"].strip(),
                "transport_lt": parse_opt_int(r.get("transport_lt")),
                "transport_cost_per_unit": parse_opt_float(r.get("transport_cost_per_unit")),
                "min_shipping_qty": parse_opt_int(r.get("min_shipping_qty")),
                "shipping_lot_size": parse_opt_int(r.get("shipping_lot_size")),
                "max_shipping_qty": parse_opt_int(r.get("max_shipping_qty")),
                "quota_pct": parse_opt_float(r.get("quota_pct")),
                "lot_sizing": parse_opt_str(r.get("lot_sizing")),
                "usage": parse_opt_str(r.get("usage")),
            }
        )

    item_locations = []
    for r in read_csv_rows(csv_dir / "item_locations.csv"):
        item_locations.append(
            {
                "location": r["location"].strip(),
                "sku": r["sku"].strip(),
                "can_procure": parse_opt_bool(r.get("can_procure")),
                "production_lt": parse_opt_int(r.get("production_lt")),
                "safety_lt_weeks": parse_opt_int(r.get("safety_lt_weeks")),
                "min_production_qty": parse_opt_int(r.get("min_production_qty")),
                "production_lot_size": parse_opt_int(r.get("production_lot_size")),
                "max_production_qty": parse_opt_int(r.get("max_production_qty")),
                "safety_stock_qty": parse_opt_float(r.get("safety_stock_qty")),
                "safety_stock_penalty": parse_opt_float(r.get("safety_stock_penalty")),
                "max_inventory_qty": parse_opt_float(r.get("max_inventory_qty")),
                "excess_inventory_penalty": parse_opt_float(r.get("excess_inventory_penalty")),
                "min_procurement_qty": parse_opt_int(r.get("min_procurement_qty")),
                "purchase_lot_size": parse_opt_int(r.get("purchase_lot_size")),
                "weekly_procurement_capacity": parse_opt_float(r.get("weekly_procurement_capacity")),
                "procurement_lt_weeks": parse_opt_int(r.get("procurement_lt_weeks")),
                "safety_stock_weeks": parse_opt_float(r.get("safety_stock_weeks")),
                "excess_inventory_buffer_ratio": parse_opt_float(
                    r.get("excess_inventory_buffer_ratio")
                ),
                "price": parse_opt_float(r.get("price")),
                "cost": parse_opt_float(r.get("cost")),
                "procurement_unit_cost": parse_opt_float(r.get("procurement_unit_cost")),
                "fixed_procurement_cost": parse_opt_float(r.get("fixed_procurement_cost")),
                "variable_manufacturing_cost": parse_opt_float(r.get("variable_manufacturing_cost")),
                "setup_cost": parse_opt_float(r.get("setup_cost")),
                "setup_time_hours": parse_opt_float(r.get("setup_time_hours")),
                "min_remaining_shelf_life_weeks": parse_opt_int(r.get("min_remaining_shelf_life_weeks")),
                "variable_selling_cost": parse_opt_float(r.get("variable_selling_cost")),
                "variable_cost": parse_opt_float(r.get("variable_cost")),
                "terminal_inventory_value": parse_opt_float(r.get("terminal_inventory_value")),
                "shortage_penalty": parse_opt_float(r.get("shortage_penalty")),
                "backlog_penalty_per_week": parse_opt_float(r.get("backlog_penalty_per_week")),
                "max_delay_weeks": parse_opt_int(r.get("max_delay_weeks")),
                "goods_receipt_days": parse_opt_float(r.get("goods_receipt_days")),
                "goods_issue_days": parse_opt_float(r.get("goods_issue_days")),
                "shelf_life_weeks": parse_opt_int(r.get("shelf_life_weeks")),
                "expired_stock_penalty": parse_opt_float(r.get("expired_stock_penalty")),
                "sourcing_mode": parse_opt_str(r.get("sourcing_mode")),
                "expired_stock": parse_opt_str(r.get("expired_stock")),
                "lot_sizing": parse_opt_str(r.get("lot_sizing")),
                "safety_stock_basis": parse_opt_str(r.get("safety_stock_basis")),
                "demand_policy": parse_opt_str(r.get("demand_policy")),
                "prebuild_max_weeks": parse_opt_int(r.get("prebuild_max_weeks")),
            }
        )

    locations = []
    for r in read_csv_rows(csv_dir / "locations.csv"):
        locations.append(
            {
                "location": r["location"].strip(),
                "holding_cost": parse_opt_float(r.get("holding_cost")),
                "holding_cost_rate": parse_opt_float(r.get("holding_cost_rate")),
                "max_storage_capacity": parse_opt_float(r.get("max_storage_capacity")),
                "storage_overflow_cost": parse_opt_float(r.get("storage_overflow_cost")),
                "max_storage_overflow": parse_opt_float(r.get("max_storage_overflow")),
                "allocation_priority": parse_opt_int(r.get("allocation_priority")),
                "storage_capacity_uom": (r.get("storage_capacity_uom") or "").strip() or None,
                "inbound_handling_cost": parse_opt_float(r.get("inbound_handling_cost")),
                "outbound_handling_cost": parse_opt_float(r.get("outbound_handling_cost")),
                "holding_cost_basis": parse_opt_str(r.get("holding_cost_basis")),
            }
        )

    init_inventory = []
    for r in read_csv_rows(csv_dir / "init_inventory.csv"):
        init_inventory.append(
            {
                "location": r["location"].strip(),
                "sku": r["sku"].strip(),
                "qty": float(r["qty"].strip()),
            }
        )

    scheduled_receipts = []
    for r in read_csv_rows(csv_dir / "scheduled_receipts.csv"):
        scheduled_receipts.append(
            {
                "location": r["location"].strip(),
                "sku": r["sku"].strip(),
                "due_week": r["due_week"].strip(),
                "qty": float(r["qty"].strip()),
            }
        )

    capacity_overrides = []
    for r in read_csv_rows(csv_dir / "capacity_overrides.csv"):
        capacity_overrides.append(
            {
                "location": r["location"].strip(),
                "line_id": r["line_id"].strip(),
                "week_start": r["week_start"].strip(),
                "max_capacity": float(r["max_capacity"].strip()),
            }
        )

    line_eligibility = [
        {
            "location": r["location"].strip(),
            "sku": r["sku"].strip(),
            "line_id": r["line_id"].strip(),
            "efficiency_rate": parse_opt_float(r.get("efficiency_rate")),
            "usage": parse_opt_str(r.get("usage")),
        }
        for r in read_csv_rows(csv_dir / "line_eligibility.csv")
    ]
    uom_factors = [
        {"sku": r["sku"].strip(), "uom": r["uom"].strip(), "factor": float(r["factor"].strip())}
        for r in read_csv_rows(csv_dir / "uom_factors.csv")
    ]
    init_lots = [
        {
            "location": r["location"].strip(),
            "sku": r["sku"].strip(),
            "qty": float(r["qty"].strip()),
            "expiry_week": (r.get("expiry_week") or "").strip() or None,
        }
        for r in read_csv_rows(csv_dir / "init_lots.csv")
    ]
    quantity_limits = [
        {
            "type": r["type"].strip(),
            "location": r["location"].strip(),
            "sku": r["sku"].strip(),
            "from_location": parse_opt_str(r.get("from_location")),
            "week_start": parse_opt_str(r.get("week_start")),
            "max_qty": parse_opt_float(r.get("max_qty")),
            "min_qty": parse_opt_float(r.get("min_qty")),
        }
        for r in read_csv_rows(csv_dir / "quantity_limits.csv")
    ]
    transport_capacities = [
        {
            "from_location": r["from_location"].strip(),
            "to_location": r["to_location"].strip(),
            "week_start": parse_opt_str(r.get("week_start")),
            "max_capacity": float(r["max_capacity"].strip()),
            "uom": parse_opt_str(r.get("uom")),
        }
        for r in read_csv_rows(csv_dir / "transport_capacities.csv")
    ]
    calendar_closures = [
        {
            "type": r["type"].strip(),
            "location": parse_opt_str(r.get("location")),
            "from_location": parse_opt_str(r.get("from_location")),
            "to_location": parse_opt_str(r.get("to_location")),
            "week_start": r["week_start"].strip(),
        }
        for r in read_csv_rows(csv_dir / "calendar_closures.csv")
    ]
    demand_classes = [
        {
            "demand_class": r["demand_class"].strip(),
            "above_qty": parse_opt_float(r.get("above_qty")) or 0.0,
            "priority": parse_opt_int(r.get("priority")),
            "shortage_penalty_factor": parse_opt_float(r.get("shortage_penalty_factor")),
        }
        for r in read_csv_rows(csv_dir / "demand_classes.csv")
    ]
    demand_details = [
        {
            "location": r["location"].strip(),
            "sku": r["sku"].strip(),
            "week_start": r["week_start"].strip(),
            "demand_class": r["demand_class"].strip(),
            "qty": float(r["qty"].strip()),
        }
        for r in read_csv_rows(csv_dir / "demand_details.csv")
    ]
    plan_change_limits = [
        {
            "type": r["type"].strip(),
            "location": parse_opt_str(r.get("location")),
            "sku": parse_opt_str(r.get("sku")),
            "from_week": parse_opt_int(r.get("from_week")),
            "to_week": parse_opt_int(r.get("to_week")),
            "max_change_qty": parse_opt_float(r.get("max_change_qty")),
            "max_change_pct": parse_opt_float(r.get("max_change_pct")),
        }
        for r in read_csv_rows(csv_dir / "plan_change_limits.csv")
    ]
    handling_capacities = [
        {
            "location": r["location"].strip(),
            "week_start": parse_opt_str(r.get("week_start")),
            "max_capacity": float(r["max_capacity"].strip()),
            "uom": parse_opt_str(r.get("uom")),
        }
        for r in read_csv_rows(csv_dir / "handling_capacities.csv")
    ]
    transport_vehicles = [
        {
            "from_location": r["from_location"].strip(),
            "to_location": r["to_location"].strip(),
            "vehicle_type": parse_opt_str(r.get("vehicle_type")),
            "capacity": float(r["capacity"].strip()),
            "uom": parse_opt_str(r.get("uom")),
            "fixed_cost": parse_opt_float(r.get("fixed_cost")) or 0.0,
            "max_vehicles": parse_opt_int(r.get("max_vehicles")),
        }
        for r in read_csv_rows(csv_dir / "transport_vehicles.csv")
    ]
    sourcing_quotas = [
        {
            "type": r["type"].strip(),
            "location": r["location"].strip(),
            "sku": r["sku"].strip(),
            "from_location": parse_opt_str(r.get("from_location")),
            "share_pct": float(r["share_pct"].strip()),
            "valid_from": parse_opt_str(r.get("valid_from")),
            "valid_to": parse_opt_str(r.get("valid_to")),
            "over_penalty": parse_opt_float(r.get("over_penalty")),
            "under_penalty": parse_opt_float(r.get("under_penalty")),
        }
        for r in read_csv_rows(csv_dir / "sourcing_quotas.csv")
    ]
    lead_time_periods = [
        {
            "type": r["type"].strip(),
            "location": r["location"].strip(),
            "sku": r["sku"].strip(),
            "from_location": parse_opt_str(r.get("from_location")),
            "valid_from": parse_opt_str(r.get("valid_from")),
            "valid_to": parse_opt_str(r.get("valid_to")),
            "lead_time_weeks": int(r["lead_time_weeks"].strip()),
        }
        for r in read_csv_rows(csv_dir / "lead_time_periods.csv")
    ]
    cost_tiers = [
        {
            "type": r["type"].strip(),
            "location": r["location"].strip(),
            "sku": r["sku"].strip(),
            "from_location": parse_opt_str(r.get("from_location")),
            "above_qty": float(r["above_qty"].strip()),
            "unit_cost": float(r["unit_cost"].strip()),
        }
        for r in read_csv_rows(csv_dir / "cost_tiers.csv")
    ]
    substitutions = [
        {
            "location": parse_opt_str(r.get("location")),
            "from_sku": r["from_sku"].strip(),
            "to_sku": r["to_sku"].strip(),
            "valid_from": r["valid_from"].strip(),
            "ratio": parse_opt_float(r.get("ratio")),
            "use_up": parse_opt_bool(r.get("use_up")),
            "use_up_until": parse_opt_str(r.get("use_up_until")),
            "both_directions": parse_opt_bool(r.get("both_directions")),
        }
        for r in read_csv_rows(csv_dir / "substitutions.csv")
    ]
    scope_path = csv_dir / "planning_scope.json"
    planning_scope = (
        json.loads(scope_path.read_text(encoding="utf-8")) if scope_path.exists() else None
    )

    return {
        "config": config,
        "facts": facts,
        "lines": lines,
        "bom": bom,
        "transport_routes": transport_routes,
        "item_locations": item_locations,
        "locations": locations,
        "init_inventory": init_inventory,
        "scheduled_receipts": scheduled_receipts,
        "backorder_skus": [],
        "capacity_overrides": capacity_overrides,
        "line_eligibility": line_eligibility,
        "recipes": recipes,
        "firm_recipe_production": firm_recipe_production,
        "uom_factors": uom_factors,
        "init_lots": init_lots,
        "quantity_limits": quantity_limits,
        "transport_capacities": transport_capacities,
        "calendar_closures": calendar_closures,
        "demand_classes": demand_classes,
        "demand_details": demand_details,
        "plan_change_limits": plan_change_limits,
        "handling_capacities": handling_capacities,
        "transport_vehicles": transport_vehicles,
        "sourcing_quotas": sourcing_quotas,
        "lead_time_periods": lead_time_periods,
        "cost_tiers": cost_tiers,
        "substitutions": substitutions,
        "planning_scope": planning_scope,
    }


def main() -> None:
    parser = argparse.ArgumentParser(
        description="Convert CSV master/transaction templates into OptimizeRequestPayload JSON."
    )
    parser.add_argument(
        "--csv-dir",
        type=Path,
        default=Path("templates/csv"),
        help="Directory containing CSV input files",
    )
    parser.add_argument(
        "--output",
        type=Path,
        default=Path("request_from_csv.json"),
        help="Output JSON file path",
    )
    args = parser.parse_args()

    payload = build_payload(args.csv_dir)
    args.output.write_text(
        json.dumps(payload, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
    )
    print(f"Wrote JSON request payload to: {args.output}")


if __name__ == "__main__":
    main()
