# データ辞書・スキーマ定義 (Data Dictionary & Schema Reference)

本ドキュメントでは、`scm-lp-optimizer` の入力 JSON (`OptimizeRequestPayload`) および出力 JSON (`OptimizeResponsePayload`)、ならびに `templates/csv/` の各テーブルの項目仕様を定義します。

---

## 1. 入力ルート構造 (`OptimizeRequestPayload`)

| フィールド名 | 型 | 必須 | 説明 |
| :--- | :--- | :---: | :--- |
| `config` | `SolverConfig` | 任意 | コスト係数・ペナルティ・求解モードの設定（省略時はデフォルト値適用） |
| `facts` | ` Vec<FactRow>` | **必須** | 拠点×品目×週ごとの需要・現行計画トランザクション |
| `lines` | `Vec<ProductionLineRow>` | 任意 | 製造ラインおよび能力マスタ |
| `bom` | `Vec<BomRow>` | 任意 | 部品表（BOM）・製造速度・歩留まり・スクラップ率マスタ |
| `transport_routes` | `Vec<TransportRouteRow>` | 任意 | 拠点間輸送ルート・輸送リードタイム・輸送費・クォータマスタ |
| `item_locations` | `Vec<ItemLocationRow>` | 任意 | 拠点×品目別のロットサイズ・リードタイム・単価・原価・安全在庫週数マスタ |
| `locations` | `Vec<LocationRow>` | 任意 | 拠点別の保管費・保管能力マスタ |
| `line_eligibility` | `Vec<LineEligibilityRow>` | 任意 | 代替ライン |
| `recipes` | `Vec<RecipeRow>` | 任意 | 追加の製法（部材・ライン・費用の違う作り方） |
| `firm_recipe_production` | `Vec<FirmRecipeProductionRow>` | 任意 | 確定した生産のうち、追加の製法で作る分 |
| `uom_factors` | `Vec<UomFactorRow>` | 任意 | 保管単位・輸送能力の単位の換算係数 |
| `init_lots` | `Vec<InitLotRow>` | 任意 | 期首ロット（失効週） |
| `init_inventory` | `Vec<InitInventoryRow>` | 任意 | 計画開始時点（$t=0$ 期首）の初期在庫データ |
| `scheduled_receipts` | `Vec<ScheduledReceiptRow>` | 任意 | すでに発注済みで計画期間中に着荷する確定入荷予定データ |
| `capacity_overrides` | `Vec<CapacityOverrideRow>` | 任意 | 特定週のライン能力オーバーライド（休日稼働・定期修繕など） |
| `quantity_limits` | `Vec<QuantityLimitRow>` | 任意 | 生産・発注・輸送・在庫・総入庫の週別の上限（在庫と総入庫は下限も） |
| `transport_capacities` | `Vec<TransportCapacityRow>` | 任意 | 区間ごとの輸送能力（全品目の合計） |
| `calendar_closures` | `Vec<CalendarClosureRow>` | 任意 | 出荷・入荷・輸送を休む週 |
| `demand_classes` | `Vec<DemandClassRow>` | 任意 | 需要区分ごとの優先順位とペナルティの倍率 |
| `demand_details` | `Vec<DemandDetailRow>` | 任意 | 需要の区分別の内訳 |
| `plan_change_limits` | `Vec<PlanChangeLimitRow>` | 任意 | 前回計画からの変動幅の上限 |
| `handling_capacities` | `Vec<HandlingCapacityRow>` | 任意 | 拠点の荷役能力 |
| `transport_vehicles` | `Vec<TransportVehicleRow>` | 任意 | 輸送手段の積載量と1台あたりの固定費 |
| `sourcing_quotas` | `Vec<SourcingQuotaRow>` | 任意 | 生産・輸送・調達の目標配分（期間別） |
| `lead_time_periods` | `Vec<LeadTimePeriodRow>` | 任意 | 期間別のリードタイム |
| `cost_tiers` | `Vec<CostTierRow>` | 任意 | 数量別の単価 |
| `substitutions` | `Vec<SubstitutionRow>` | 任意 | 後継品への切り替え |
| `planning_scope` | `PlanningScope?` | 任意 | 計画する拠点・品目・週の範囲（部分計画） |
| `backorder_skus` | `Vec<String>` | 任意 | 品切れ時に翌週へバックオーダー（受注残）として繰り越す対象 SKU のリスト |
| `request_map` | `Vec<RequestMapEntry>` | 任意 | 無制約MRPパス（Pass-1）の要求量マップ（`production_request` / `replenishment_request` 記録用） |
| `request_kind_map` | `Vec<RequestKindEntry>` | 任意 | 各拠点×品目の要求種別（`"production_qty"` または `"replenishment_qty"`） |

---

## 2. ソルバー設定 (`config`: `SolverConfig`)

| フィールド名 | 型 | デフォルト値 | 説明 |
| :--- | :--- | :---: | :--- |
| `holding_cost` | `f64` | `1.0` | デフォルトの在庫保管コスト（1単位・1週間あたり） |
| `shortage_penalty` | `f64` | `1000.0` | 需要未充足（品切れ）1単位あたりのペナルティコスト |
| `procurement_cost` | `f64` | `0.1` | 外部サプライヤーからのデフォルト調達コスト（1単位あたり） |
| `production_cost` | `f64` | `5.0` | デフォルトの製造コスト（1単位あたり） |
| `replenishment_cost` | `f64` | `2.0` | デフォルトの拠点間輸送補充コスト（1単位あたり） |
| `ss_violation_penalty` | `f64` | `100.0` | 安全在庫ターゲット未達1単位・1週間あたりのペナルティコスト |
| `backlog_penalty_per_week` | `f64` | `50.0` | `backorder_skus` 対象品目のバックオーダー繰り越し1週間あたりの追加ペナルティ |
| `plan_stability_lambda` | `f64` | `0.0` | 前回計画からの変動抑制ペナルティ係数 $\lambda$（`> 0` で有効化） |
| `profit_maximization` | `bool` | `false` | `false` はコスト最小化、`true` は利益最大化。CLI の `--objective` で上書き可能。必要項目の対比表は [README 5.3](../README.md#53-利益最大化とコスト最小化の必要項目-対比表) |
| `terminal_lookback_weeks` | `usize?` | `4` | 計画期間末尾の安全在庫計算時に外挿する直近需要の平均参照週数 |
| `formulation_mode` | `String` | `"scipy"` | `"scipy"`（輸送エッジ変数 `TR` を展開）または `"glop"`（補充変数 `R` に直接クォータ係数を適用） |
| `ss_penalty_cost_ratio` | `f64` | `1.0` | 安全在庫割れペナルティを供給単位コストに比例して引き上げる係数。利益最大化では別に上限がかかる |
| `terminal_inventory_value_ratio` | `f64` | `0.95` | 最終週の在庫を供給単位コストの何倍で評価するか（0〜0.99）。評価するのは最終週の安全在庫目標までの在庫だけ |
| `dynamic_sourcing` | `bool` | `false` | クォータ指定のない複数ルートの着地で、経路選択を LP に任せる。経路ごとの出荷量は LP の経路別輸送量で整数化し、PSI の出荷欄・供給クリップ・`transport_flows` はどれもこの経路別出荷量を使う（互換モードでは単一調達で選ばれた経路のみ） |
| `solver` | `String` | `"lp"` | `"lp"` / `"highs"` / `"milp"`（下記「MILP バックエンド」参照） |
| `milp_time_limit_secs` | `f64` | `60.0` | `milp` と `highs` の時間制限（秒） |
| `milp_relative_gap` | `f64` | `0.005` | MILP の相対ギャップ |
| `legacy_openscm_parity` | `bool` | `false` | openSCM の挙動をそのまま再現する互換モード。`true` にすると、期末在庫評価を全量に付け、LP 解の 1e-7 超の値をロット丸めの対象にする（既定では評価は安全在庫目標まで、1e-3 以下の値は誤差として 0 扱い）。輸送ロットの経路別適用と、丸め後の発注を調達能力に収める処理も行わない |
| `demand_priority` | `String` | `"cost"` | 需要区分の扱い。`"cost"` はペナルティの倍率で比べ、`"strict"` は優先順位の順に満たす（3.13） |
| `undefined_source_quota` | `String` | `"ignore"` | `sourcing_quotas` のある品目で、配分のない供給元の扱い。`"ignore"` は配分の対象外、`"zero"` は配分 0 とみなす |
| `expired_stock` | `String` | `"dispose"` | `shelf_life_weeks` を過ぎた在庫の扱い。`"dispose"` は使える最後の週の終わりに廃棄し、`"continue"` は使い続けて、超過1個・1週ごとに `expired_stock_penalty` を付ける |
| `plan_mode` | `String` | `"network"` | `"network"` は生産・調達・輸送を同時に計画する。`"deployment"` は生産と調達を `facts` の数量に固定し、輸送だけを計画する（3.22） |
| `deployment_rule` | `String` | `"cost"` | `"deployment"` で供給が足りないときの分け方。`"cost"` は費用で決め、`"proportional"` は各拠点の欠品が需要に対して同じ割合になるように分け、`"priority"` は `locations.allocation_priority` の小さい順に満たす |
| `cost_weights` | `Object` | 全て `1.0` | コスト種別ごとの重み（下記 2.1） |
| `constraints` | `Object` | 全て `true` | 制約の種類ごとの有効・無効（下記 2.2） |
| `holding_cost_basis` | `String` | `"ending"` | 保管コストを掛ける在庫。`"ending"` は週末在庫、`"average"` は週初と週末の平均 |
| `safety_stock_basis` | `String` | `"quantity"` | 安全在庫の不足の評価方法。`"quantity"` は不足1個あたり一定、`"ratio"` は目標に対する不足の割合が大きいほど1個あたりを高くし、不足を目標に比例して分け合う |
| `highs_threads` | `usize` | `1` | `highs` / `milp` のスレッド数。`time_decomposition` では同時に解く問題の数。`0` は HiGHS に任せる。論理 CPU 数が上限。複数スレッドの MILP は、`milp_relative_gap` の範囲内で別の計画になることがある |

### 2.1 コストの重み (`cost_weights`)

目的関数の係数に掛ける倍率です。0 以上の値を指定します。指定した種別のコストだけが変わり、書かなかった種別は `1.0` です。`cost_summary` の金額には重みを掛けません。

| キー | 対象 |
| :--- | :--- |
| `production` | 生産コスト（代替ラインの追加費用を含む） |
| `setup` | 段取り費（MILP のみ） |
| `procurement` | 調達コスト |
| `transport` | 輸送コスト（輸送手段の固定費と荷役の費用を含む） |
| `holding` | 在庫保管コスト |
| `shortage` | 欠品ペナルティ（利益最大化では純単価） |
| `backlog` | 受注残の繰り越しペナルティ |
| `safety_stock` | 安全在庫の未達ペナルティ |

期末在庫の評価額は、重みを掛けた供給単位コストの 99% を上限にします。重みを下げたときに、在庫を積み増すほど得になるのを防ぐためです。計画変更の抑制は `plan_stability_lambda`、期末在庫の評価は `terminal_inventory_value_ratio` で調整します。

### 2.1.1 整数で解く週数 (`discrete_weeks`)

`solver = "milp"` のときだけ使います。先頭から何週目までを整数・段取りつきで計画するかを、項目別に指定します。省略すると全期間です。

| キー | 対象 |
| :--- | :--- |
| `production_lots` | 生産のロットサイズ |
| `setups` | 生産の最小数量、段取り費・段取り時間、段取りの引き継ぎ、部品表の固定消費 |
| `shipping` | 輸送の最小数量とロット（到着週で数える） |
| `procurement` | 発注の最小数量、ロット、固定費（発注週で数える） |

対象週より先は1個単位で計画し、丸めの後もロットの倍数にはしません。段取り時間と固定の材料消費は、計画にも在庫の計算にも含めません。段取り費と発注の固定費は、計画では考慮しませんが `final_plan` には計上します。未知のキーは入力エラーになります。

### 2.1.2 期間ごとに分けて解く (`time_decomposition`)

`solver = "milp"` のときだけ使います。整数が多く、全期間を一度に解くと制限時間内に良い計画が得られないときに指定します。省略すると全期間を一度に解きます。

```json
"time_decomposition": { "window_weeks": 2, "fixed_weeks": 1 }
```

| キー | 型 | 既定 | 内容 |
| :--- | :--- | :--- | :--- |
| `window_weeks` | `usize` | 必須 | 一度に整数を決める週数（1以上）。整数で計画する週数以上なら、全期間を一度に解く |
| `fixed_weeks` | `usize` | `window_weeks` の半分（切り上げ） | そのうち確定する週数（1以上、`window_weeks` 以下）。次の区間はこの週数だけ後から始まる |
| `replanned_items` | `string` | `"near"` | 一部の品目の整数を決めるときに、数量を見直す品目。`"near"` は能力や部品を共有する品目だけ、`"all"` はすべての品目。`"all"` は時間が長くかかる |
| `improve` | `bool` | `false` | `true` なら、残り時間で計画の一部を解き直し、費用を下げる。改善が続く間は `milp_time_limit_secs` まで計算する |

- `fixed_weeks` は `window_weeks` より小さくしてください。同じにすると区間が重ならず、次の週の需要に備えられないため、欠品が増えることがあります。
- `milp_time_limit_secs` は全体の制限時間です。区間ごとの計算で計画が見つからなければ、残り時間で全期間を一度に解きます。
- `highs_threads` を2以上にすると、互いに影響しない品目のまとまりを同時に解きます。
- `run_stats.mip_gap` は、整数の条件を外した計画の費用との差です。実際の最適値との差は、これより小さくなります。
- `run_stats.solver_status` は、`mip_gap` が `milp_relative_gap` 以下なら `optimal`、制限時間で打ち切った区間があれば `time_limit`、それ以外は `feasible` です。
- `legacy_openscm_parity` とは併用できません。未知のキーは入力エラーになります。

### 2.2 制約の切り替え (`constraints`)

`false` にした制約は、マスタを変えずに計算から外れます。

| キー | 外れる制約 |
| :--- | :--- |
| `production_capacity` | ラインと拠点の生産能力。稼働率は出力され、100% を超えることがある。代替ラインは使わない |
| `storage_capacity` | `locations.max_storage_capacity` |
| `procurement_capacity` | `item_locations.weekly_procurement_capacity` |
| `capacity_overrides` | 週別の能力。全週で通常の能力を使う |
| `lot_sizes` | 生産・輸送・調達の最小数量とロット、最大ロット（計画は1個単位） |
| `shelf_life` | `init_lots` の失効と `item_locations.shelf_life_weeks` |
| `transport_capacity` | `transport_capacities` |
| `quantity_limits` | `quantity_limits` |
| `calendar` | `calendar_closures` |
| `handling_capacity` | `handling_capacities` |

安全在庫を考慮しない場合は `cost_weights.safety_stock` を `0` にします。

`cost_weights` と `constraints` に未知のキーがあると、入力エラーになります。

---

## 3. トランザクション・マスタ各テーブル定義

### 3.1 週次計画ファクト (`facts` / `facts.csv`)
計画対象となるすべての `(location, sku, week_start)` の組み合わせを格納します。`week_start` は `YYYY-MM-DD` 形式で、すべての週が7日間隔である必要があります。

| フィールド名 | 型 | 必須 | デフォルト | 説明 |
| :--- | :--- | :---: | :---: | :--- |
| `location` | `String` | **必須** | - | 拠点コード（例: `"PLANT-A"`, `"DC-EAST"`） |
| `sku` | `String` | **必須** | - | 品目コード（例: `"FG-1"`, `"RAW-1"`） |
| `week_start` | `String` | **必須** | - | 週開始日（`YYYY-MM-DD` 形式、7日等間隔） |
| `sales_qty` | `f64` | 任意 | `0.0` | 当該拠点・品目・週の顧客販売需要（独立需要） |
| `dependent_demand_qty` | `f64` | 任意 | `0.0` | 従属需要（参考保持値。LP内部ではBOMと輸送ルートから動的に拘束されます） |
| `production_qty` | `i64` | 任意 | `0` | 現行（前回）の計画生産量。フリーズフェンス内固定値や計画安定化ペナルティの基準値として使用され、最適化後に上書き返却されます |
| `replenishment_qty` | `i64` | 任意 | `0` | 現行（前回）の計画補充入荷量。最適化後に上書き返却されます |
| `order_release_qty` | `i64?` | 任意 | `null` | 外部サプライヤーへの購買発注量（最適化後に上書き返却されます） |
| `safety_stock_weeks` | `f64?` | 任意 | `null` | `item_locations.safety_stock_weeks` が未設定の場合のフォールバック安全在庫週数 |
| `production_fence_weeks` | `i64?` | 任意 | `0` | 生産計画を現行値に固定するフリーズフェンス週数（先頭からの週数） |
| `replenishment_fence_weeks` | `i64?` | 任意 | `0` | 補充計画を現行値に固定するフリーズフェンス週数（先頭からの週数） |
| `is_fixed` | `bool` | 任意 | `false` | 確定バケット（P/R を固定） |
| `unit_price` | `f64?` | 任意 | `null` | 週別販売単価（利益最大化のみ。なければ `item_locations.price`） |

> **補足**: `FactRow` には `#[serde(flatten)]` が設定されているため、上記以外のカスタム列（例: `version_id`, `beginning_inventory` 等）を入力 JSON に含めた場合も、欠落せずそのまま出力 `facts` に保持（ラウンドトリップ）されます。

---

### 3.2 製造ラインマスタ (`lines` / `lines.csv`)

| フィールド名 | 型 | 必須 | デフォルト | 説明 |
| :--- | :--- | :---: | :---: | :--- |
| `location` | `String` | **必須** | - | 工場拠点コード |
| `line_id` | `String` | **必須** | - | 製造ラインID |
| `max_capacity` | `f64` | **必須** | - | 週あたりの最大生産数量能力（数量ベース制約時および拠点合計能力の算出に使用） |
| `available_hours_per_week` | `f64?` | 任意 | `120.0` | 週あたりの利用可能稼働時間（時間ベース能力制約時に使用） |
| `overtime_cost` | `f64?` | 任意 | `null` | 能力を1単位拡張する費用（残業など）。未設定なら能力は必ず守る |
| `max_overtime` | `f64?` | 任意 | 無制限 | 1週間に拡張できる能力の上限。`overtime_cost` が必要 |
| `min_usage` | `f64?` | 任意 | `null` | 毎週の最低稼働。`min_usage_penalty` が必要 |
| `min_usage_penalty` | `f64?` | 任意 | `null` | 最低稼働に1単位足りないときのペナルティ |
| `setup_carryover` | `bool` | 任意 | `false` | 段取りを翌週に引き継ぐ（MILP のみ） |
| `setup_item` | `String?` | 任意 | `null` | 計画の開始時点で段取りが済んでいる品目。`setup_carryover: true` が必要（ないと入力エラー） |

- 能力拡張と最低稼働の4項目の単位は、ラインの能力と同じです。稼働時間で計画するライン（`available_hours_per_week` があり、全品目に `rate_per_hour` がある）は時間、それ以外は数量です。
- 能力が 0 の週は拡張できません。最低稼働は、その週の通常能力を超えません。
- 最低稼働は生産だけで数え、段取り時間を含みません。需要が足りなければ、在庫になる分も生産します。

`setup_carryover: true` のラインでは、前の週から同じ品目の段取りが続いていれば、新しい段取りをしません。

- 段取り費、段取り時間、部品表の `fixed_quantity` は、段取りを始めた週に1回だけ計上します。始めた週は `line_utilizations[].sku_breakdown[].setup_start` に出ます。
- `min_production_qty` と `production_lot_size` は、1回の段取りで作る全週の合計に適用します。週ごとの数量はロットの倍数になりません。`max_production_qty` は週ごとの上限のままです。
- 始められる段取りは、1つのラインで週に1回です。1週間に作れるのは、前の週から続く品目と、新しく段取りした品目の、最大2品目です。段取り費も段取り時間もない品目も、この制限を受けます。
- 別の品目の段取りを始めると、前の段取りは終わります。生産のない週をはさんでも、別の品目の段取りがなければ続きます。
- 計画の開始時点では、`setup_item` の品目の段取りが済んでいるものとします。別の品目の段取りを始めるまで、段取り費、段取り時間、`fixed_quantity` を計上せずに生産できます。開始前に作った数量は分からないため、この続きの生産には最小数量を適用しません。ロットの倍数は、計画期間内の合計に適用します。省略すると、どの品目の段取りもされていないものとします。
- 引き継ぐのは `discrete_weeks.setups` の週までです。ロットの倍数にするのは、`discrete_weeks.production_lots` の週までに終わる段取りです。
- 確定数量は必ず守ります。段取り費と固定の材料消費は計上し、段取り時間は能力から引きません。確定数量が2品目以上ある週は、その品目すべての段取りを認め、ほかの品目の段取りは始めません。確定数量はロットの計算に入れません。確定数量を含む段取りには、最小数量を適用しません。
- このラインの品目は、`line_eligibility` で別のラインと併用できません（入力エラー）。別のラインの品目の代替ラインにもできません。
- `constraints.production_capacity: false` では、拡張も最低稼働も使いません。

---

### 3.3 部品表マスタ (`bom` / `bom.csv`)

| フィールド名 | 型 | 必須 | デフォルト | 説明 |
| :--- | :--- | :---: | :---: | :--- |
| `target_location` | `String` | **必須** | - | 親品目を製造する拠点コード |
| `parent_sku` | `String` | **必須** | - | 親品目（完成品・半製品）コード |
| `child_sku` | `String` | **必須** | - | 子品目（原材料・部品）コード |
| `quantity` | `f64` | **必須** | - | 親品目1単位あたりの子品目基準所要量 |
| `fixed_quantity` | `f64?` | 任意 | `null` | 生産量と関係なく、生産する週ごとに1回消費する量（MILP のみ）。歩留まりとスクラップ率では割り増さない |
| `line_id` | `String?` | 任意 | `null` | 親品目を製造するラインID（`lines` マスタの `line_id` と紐づけ） |
| `rate_per_hour` | `f64?` | 任意 | `null` | 1時間あたりの親品目製造スピード（設定時は時間ベース能力制約が適用されます） |
| `yield_rate` | `f64?` | 任意 | `1.0` | 製造歩留まり率 $\eta$ $(0 < \eta \le 1.0]$ |
| `scrap_rate` | `f64?` | 任意 | `0.0` | 子部品のスクラップ率 $s$ $[0.0 \le s < 1.0)$ |
| `valid_from` / `valid_to` | `String?` | 任意 | 無期限 | 有効期間（下記「BOM 有効期間」参照） |
| `recipe_id` | `String?` | 任意 | `null` | この部材を使う製法。空欄は標準の製法。値があれば `recipes` に同じ製法の行が必要で、行の `line_id`・`rate_per_hour`・`yield_rate` は使わない（[3.24](#324-追加の製法-recipes--firm_recipe_production)） |

---

### 3.4 輸送ルートマスタ (`transport_routes` / `transport_routes.csv`)

| フィールド名 | 型 | 必須 | デフォルト | 説明 |
| :--- | :--- | :---: | :---: | :--- |
| `from_location` | `String` | **必須** | - | 出荷元拠点コード |
| `to_location` | `String` | **必須** | - | 着地拠点コード |
| `sku` | `String` | **必須** | - | 輸送対象の品目コード |
| `transport_lt` | `i64?` | 任意 | `0` | 輸送リードタイム（週単位） |
| `transport_cost_per_unit` | `f64?` | 任意 | `0.0` | 1単位あたりの輸送コスト |
| `min_shipping_qty` | `i64?` | 任意 | `0` | 最小輸送出荷数量（MOQ）。経路ごとに適用 |
| `shipping_lot_size` | `i64?` | 任意 | `1` | 輸送出荷ロット刻み単位。経路ごとに適用（`legacy_openscm_parity` では着地ごとに、最後に読んだ経路の値） |
| `max_shipping_qty` | `i64?` | 任意 | 無制限 | 最大ロット。この経路で1週間に出荷できる数量の上限 |
| `quota_pct` | `f64?` | 任意 | `null` | 同一着地・同一品目へ複数ルートがある場合の固定配分比率（全ルートに設定された場合のみ比率固定モードが有効化）。経路に輸送ロットがあると、週ごとの比率はロットの分だけずれる |
| `lot_sizing` | `String?` | 任意 | `config.constraints.lot_sizes` | `"enforce"` はこの経路のロットと最小・最大数量を守り、`"ignore"` は1個単位で計画する（[3.23](#323-行ごとの処理の選択)） |
| `usage` | `String?` | 任意 | `"auto"` | `"manual"` の経路は計画に使わない（[3.23](#323-行ごとの処理の選択)） |

---

### 3.5 品目×拠点パラメータマスタ (`item_locations` / `item_locations.csv`)

| フィールド名 | 型 | 必須 | デフォルト | 説明 |
| :--- | :--- | :---: | :---: | :--- |
| `location` | `String` | **必須** | - | 拠点コード |
| `sku` | `String` | **必須** | - | 品目コード |
| `can_procure` | `bool?` | 任意 | 自動判定 | 外部サプライヤーからの購買可否オーバーライド |
| `production_lt` | `i64?` | 任意 | `0` | 製造リードタイム（週単位） |
| `safety_lt_weeks` | `i64?` | 任意 | `0` | 安全リードタイム週数（製造開始ブロック期間に加算） |
| `min_production_qty` | `i64?` | 任意 | `0` | 最小生産数量（製造MOQ）。`lines.setup_carryover` のラインでは1回の段取りの合計に適用する |
| `production_lot_size` | `i64?` | 任意 | `1` | 生産ロット刻み単位 |
| `max_production_qty` | `i64?` | 任意 | 無制限 | 最大ロット。1週間に生産できる数量の上限 |
| `min_procurement_qty` | `i64?` | 任意 | `0` | 最小購買発注数量（購買MOQ） |
| `purchase_lot_size` | `i64?` | 任意 | `1` | 購買発注ロット刻み単位 |
| `weekly_procurement_capacity` | `f64?` | 任意 | 無制限 | 週あたりの外部購買発注上限数量 |
| `procurement_lt_weeks` | `i64?` | 任意 | `0` | 外部購買リードタイム（週単位） |
| `safety_stock_weeks` | `f64?` | 任意 | `0.0` | 目標安全在庫週数（先行何週分の需要を在庫として持つか） |
| `safety_stock_qty` | `f64?` | 任意 | `null` | 安全在庫の数量。週数の指定もあるときは、週ごとに大きいほうを使う |
| `safety_stock_penalty` | `f64?` | 任意 | 自動計算 | 安全在庫に1個・1週足りないときのペナルティ。設定すると自動計算の値を置き換える |
| `max_inventory_qty` | `f64?` | 任意 | `null` | 最大在庫（週末）。ペナルティを払えば超えられる。安全在庫の目標がこれを超えるときは、最大在庫まで下げる |
| `excess_inventory_penalty` | `f64?` | 任意 | 自動計算 | 最大在庫を1個・1週超えたときのペナルティ。既定は `config.ss_violation_penalty`（欠品ペナルティの半分が上限） |
| `excess_inventory_buffer_ratio` | `f64?` | 任意 | `1.2` | 過剰在庫クリッピング（L-10）の上限倍率 |
| `price` | `f64?` | 任意 | `null` | 販売単価（品切れペナルティ下限、利益最大化モード、および能力クリップ優先順位に使用） |
| `shortage_penalty` | `f64?` | 任意 | `null` | この拠点×品目の欠品1単位あたりのペナルティ。`price` と `config.shortage_penalty` の代わりに使い、能力クリップの優先順位でも `price` の代わりになる（コスト最小化のみ） |
| `cost` | `f64?` | 任意 | `null` | 標準原価（製造コストおよび保管費率計算に使用） |
| `procurement_unit_cost` | `f64?` | 任意 | `null` | 外部購買単価 |
| `fixed_procurement_cost` | `f64?` | 任意 | `0` | 発注する週ごとに1回かかる固定費。計画で発注をまとめるのは MILP だけ |
| `variable_manufacturing_cost` | `f64?` | 任意 | `0` | 生産コストに加算する変動製造費 |
| `variable_selling_cost` | `f64?` | 任意 | `0` | 販売単価から差し引く1単位あたりの販売変動費（利益最大化のみ） |
| `variable_cost` | `f64?` | 任意 | `cost` | 変動原価。`cost` の代わりに使う（利益最大化のみ） |
| `terminal_inventory_value` | `f64?` | 任意 | $\kappa v$ | 最終週の在庫1単位の評価額。供給単位コストの99%が上限（利益最大化のみ） |
| `setup_cost` | `f64?` | 任意 | `0` | 1回の生産ごとの固定費（MILP のみ） |
| `setup_time_hours` | `f64?` | 任意 | `0` | 1回の生産ごとの段取り時間（MILP のみ）。代替ラインも使う品目では、生産したラインごとにその能力から引く |
| `min_remaining_shelf_life_weeks` | `i64?` | 任意 | `0` | 残り期限がこの週数以内のロットは失効扱い |
| `backlog_penalty_per_week` | `f64?` | 任意 | `config` の値 | 受注残を1週繰り越すときの1個あたりのペナルティ。受注残にする品目だけ（`backorder_skus` か `demand_policy: "backorder"`） |
| `max_delay_weeks` | `i64?` | 任意 | 無制限 | 需要を遅らせてよい週数。過ぎた分は納入をあきらめ、`lost_qty` に出す。受注残にする品目だけ |
| `goods_receipt_days` / `goods_issue_days` | `f64?` | 任意 | `0` | 入庫・出庫の処理日数。輸送は出荷元の出庫と着地の入庫を合計し、調達は入庫だけを、週に切り上げてリードタイムに加える。生産には加えない |
| `shelf_life_weeks` | `i64?` | 任意 | 無期限 | 入荷・生産した週を含めて使える週数。`min_remaining_shelf_life_weeks` より大きい値を指定し、その週数を差し引いて使う（下記） |
| `expired_stock_penalty` | `f64?` | 任意 | 供給単位コスト | 期限切れのペナルティ。`expired_stock` が `"dispose"` なら廃棄1個ごと、`"continue"` なら超過1個・1週ごと。供給単位コストが 0 なら既定は `1.0`。`shelf_life_weeks` が必要 |
| `sourcing_mode` | `String?` | 任意 | `config.dynamic_sourcing` | 複数の経路があるとき、`"fixed"` はリードタイムが最短の経路だけを使い、`"dynamic"` は費用で経路を選ぶ。納品先の行に指定する（以下6項目は [3.23](#323-行ごとの処理の選択)） |
| `expired_stock` | `String?` | 任意 | `config.expired_stock` | `"dispose"` / `"continue"`。`shelf_life_weeks` が必要 |
| `lot_sizing` | `String?` | 任意 | `config.constraints.lot_sizes` | `"enforce"` は生産と調達のロットと最小・最大数量を守り、`"ignore"` は1個単位で計画する |
| `safety_stock_basis` | `String?` | 任意 | `config.safety_stock_basis` | `"quantity"` / `"ratio"` |
| `demand_policy` | `String?` | 任意 | `backorder_skus` による | 満たせない需要を、`"lost"` は失注とし、`"backorder"` は翌週以降に納める |
| `prebuild_max_weeks` | `i64?` | 任意 | 無制限 | 前倒しの上限。在庫を「先の何週分の需要＋安全在庫」までに抑える。`0` は前倒ししない |

`shelf_life_weeks` の計算は次のとおりです。

- ロットは追跡せず、古い在庫から先に使うとみなします。週末の在庫のうち、直近の `shelf_life_weeks - 1` 週に入荷した量を超える分が期限切れです。
- 期首在庫は、`init_lots` に失効週があればその週まで使えます。失効週がなければ、計画の最初の週に入荷したとみなします。
- 期限は、輸送先と、生産した親品目で数え直します。
- 廃棄した量は PSI の `expired_qty`、期限を過ぎて持っている量は `over_age_qty` に出します。

---

### 3.6 拠点マスタ (`locations` / `locations.csv`)

| フィールド名 | 型 | 必須 | デフォルト | 説明 |
| :--- | :--- | :---: | :---: | :--- |
| `location` | `String` | **必須** | - | 拠点コード |
| `holding_cost` | `f64?` | 任意 | `config.holding_cost` | 拠点固有の在庫保管コスト（1単位・1週あたり） |
| `holding_cost_rate` | `f64?` | 任意 | `null` | 原価比例の在庫保管費率（`cost` に対する**年率**。週次係数は rate/52） |
| `max_storage_capacity` | `f64?` | 任意 | 無制限 | 拠点全体の最大保管在庫数量（全SKU合計） |
| `storage_overflow_cost` | `f64?` | 任意 | `null` | 保管能力を1単位・1週超える費用。未設定なら能力は必ず守る（守れなければ実行不能） |
| `max_storage_overflow` | `f64?` | 任意 | 無制限 | 超えられる量の上限。`storage_overflow_cost` が必要 |
| `allocation_priority` | `i64?` | 任意 | `null` | 小さいほど優先。欠品コストを段階ごとに最大 +5%（コスト最小化のみ） |
| `storage_capacity_uom` | `String?` | 任意 | 基本単位 | 保管能力の単位（`uom_factors` と組み合わせる） |
| `inbound_handling_cost` / `outbound_handling_cost` | `f64?` | 任意 | `0` | 入庫・出庫1個あたりの荷役の費用。対象は 3.16 と同じ |
| `holding_cost_basis` | `String?` | 任意 | `config.holding_cost_basis` | `"ending"` / `"average"`（[3.23](#323-行ごとの処理の選択)） |

---

### 3.7 期首在庫 (`init_inventory` / `init_inventory.csv`)

| フィールド名 | 型 | 必須 | 説明 |
| :--- | :--- | :---: | :--- |
| `location` | `String` | **必須** | 拠点コード |
| `sku` | `String` | **必須** | 品目コード |
| `qty` | `f64` | **必須** | $t=0$ 期首時点の利用可能在庫数量 |

---

### 3.8 確定入荷予定 (`scheduled_receipts` / `scheduled_receipts.csv`)

| フィールド名 | 型 | 必須 | 説明 |
| :--- | :--- | :---: | :--- |
| `location` | `String` | **必須** | 着荷拠点コード |
| `sku` | `String` | **必須** | 品目コード |
| `due_week` | `String` | **必須** | 入荷予定日（`YYYY-MM-DD`。該当する週次バケットへ自動集計されます） |
| `qty` | `f64` | **必須** | 確定入荷数量 |

---

### 3.9 週別ライン能力オーバーライド (`capacity_overrides` / `capacity_overrides.csv`)

| フィールド名 | 型 | 必須 | 説明 |
| :--- | :--- | :---: | :--- |
| `location` | `String` | **必須** | 拠点コード |
| `line_id` | `String` | **必須** | ラインID |
| `week_start` | `String` | **必須** | 対象週（`YYYY-MM-DD`） |
| `max_capacity` | `f64` | **必須** | 当該週のオーバーライド最大能力（稼働時間も比率に応じて自動スケーリングされます） |

---

### 3.10 数量の上下限 (`quantity_limits` / `quantity_limits.csv`)

| フィールド名 | 型 | 必須 | 説明 |
| :--- | :--- | :---: | :--- |
| `type` | `String` | **必須** | 対象。下の表を参照 |
| `location` | `String` | **必須** | 拠点コード。`transport` では着地 |
| `sku` | `String` | **必須** | 品目コード |
| `from_location` | `String?` | `transport` で必須 | 出荷元の拠点コード |
| `week_start` | `String?` | 任意 | 対象週。省略すると全週の値になり、週を指定した行がある週はその行が優先される |
| `max_qty` | `f64?` | どちらか必須 | 上限（基本単位）。必ず守る |
| `min_qty` | `f64?` | どちらか必須 | 下限（基本単位）。`inventory` と `receipt` だけ。下回った分は安全在庫と同じペナルティになる |

| `type` | 対象 | 週の数え方 |
| :--- | :--- | :--- |
| `production` | 生産量 | 完成週 |
| `procurement` | 発注量 | 発注週 |
| `transport` | 出荷元から着地への輸送量 | 出荷週 |
| `inventory` | 期末在庫 | その週の終わり |
| `receipt` | 総入庫（生産、輸送入荷、購買入荷、入荷予定の合計） | 入庫週 |

- 同じ対象・同じ週の行が複数あるときは、厳しいほうを使います。
- `inventory` の下限は、その週の安全在庫目標を引き上げます。
- 期首在庫などのために在庫の上限を守れないときは、該当する拠点・品目・週と、減らせる限度を示す入力エラーになります。

---

### 3.11 輸送能力 (`transport_capacities` / `transport_capacities.csv`)

| フィールド名 | 型 | 必須 | 説明 |
| :--- | :--- | :---: | :--- |
| `from_location` | `String` | **必須** | 出荷元の拠点コード |
| `to_location` | `String` | **必須** | 着地の拠点コード |
| `week_start` | `String?` | 任意 | 出荷週。省略時の扱いは 3.10 と同じ |
| `max_capacity` | `f64` | **必須** | この区間で1週間に出荷できる量（全品目の合計） |
| `uom` | `String?` | 任意 | `max_capacity` の単位。`uom_factors` で換算する。省略または `"BASE"` は基本単位 |

同じ区間に単位の違う行（パレットと重量など）があるときは、それぞれを守ります。

---

### 3.12 休業週 (`calendar_closures` / `calendar_closures.csv`)

| フィールド名 | 型 | 必須 | 説明 |
| :--- | :--- | :---: | :--- |
| `type` | `String` | **必須** | `shipping`: 拠点から出荷しない / `receiving`: 拠点に輸送と購買が入荷しない / `transport`: 区間で出荷しない |
| `location` | `String?` | `shipping`・`receiving` で必須 | 拠点コード |
| `from_location`, `to_location` | `String?` | `transport` で必須 | 区間 |
| `week_start` | `String` | **必須** | 休む週。`transport` は出荷週 |

- 休業週をまたぐ輸送のリードタイムは延びません。
- `scheduled_receipts` は休業週でも入荷します。生産を止める週は `capacity_overrides` か `quantity_limits` で指定します。

---

### 3.13 需要区分 (`demand_classes` / `demand_classes.csv`)

| フィールド名 | 型 | 必須 | 説明 |
| :--- | :--- | :--- | :--- |
| `demand_class` | `String` | **必須** | 区分の名前（受注、予測、顧客グループなど） |
| `above_qty` | `f64` | 任意 | 区分の週の需要のうち、この量を超える分に適用する（既定 0）。同じ区分に複数の行を置くと、数量の区間ごとに変えられる |
| `priority` | `i64?` | 任意 | 小さいほど優先。`config.demand_priority = "strict"` のときだけ使う |
| `shortage_penalty_factor` | `f64?` | 任意 | 品目の欠品ペナルティと繰り越しペナルティに掛ける倍率（既定 1）。利益最大化では使わない |

- `"cost"`（既定）では、倍率の高い区分ほど欠品になりにくくなります。
- `"strict"` では、優先順位の高い区分の欠品を先に最小にします。費用がどれだけ高くても、下位の区分のために上位の区分を欠品にしません。区分の数だけ繰り返し解くため、計算時間が延びます。

---

### 3.14 需要の内訳 (`demand_details` / `demand_details.csv`)

| フィールド名 | 型 | 必須 | 説明 |
| :--- | :--- | :--- | :--- |
| `location`, `sku`, `week_start` | `String` | **必須** | `facts` の行 |
| `demand_class` | `String` | **必須** | `demand_classes` にある区分 |
| `qty` | `f64` | **必須** | その週の `sales_qty` のうち、この区分の数量 |

- 需要の合計は `facts.sales_qty` です。内訳に無い残りは区分なし（`UNCLASSIFIED`、倍率 1、優先順位は最後）になります。
- 後の週の優先度が高い需要のために、在庫を残して手前の週の低い区分を欠品にすることがあります。

---

### 3.15 変動幅の上限 (`plan_change_limits` / `plan_change_limits.csv`)

| フィールド名 | 型 | 必須 | 説明 |
| :--- | :--- | :--- | :--- |
| `type` | `String` | **必須** | `production`: `production_qty` / `replenishment`: `replenishment_qty` / `procurement`: `order_release_qty` |
| `location`, `sku` | `String?` | 任意 | 対象。省略すると全拠点・全品目 |
| `from_week`, `to_week` | `usize?` | 任意 | 計画の何週目から何週目までか（1 から数える。既定は全期間） |
| `max_change_qty` | `f64?` | どちらか必須 | `facts` の計画値から増減できる数量 |
| `max_change_pct` | `f64?` | どちらか必須 | `facts` の計画値に対する増減の割合（%）。両方あれば大きいほう |

- 上側は必ず守り、足りない分は欠品になります。
- 能力や材料が足りないときだけ下側を下回り、警告 `limit_not_met` を返します。
- 割合だけの指定では、計画値が 0 のセルは 0 のままです。

---

### 3.16 荷役能力 (`handling_capacities` / `handling_capacities.csv`)

| フィールド名 | 型 | 必須 | 説明 |
| :--- | :--- | :--- | :--- |
| `location` | `String` | **必須** | 拠点コード |
| `week_start` | `String?` | 任意 | 対象週。省略時の扱いは 3.10 と同じ |
| `max_capacity` | `f64` | **必須** | 1週間の入庫と出庫の合計の上限（全品目） |
| `uom` | `String?` | 任意 | `max_capacity` の単位。`uom_factors` で換算する |

- 入庫は、輸送と調達の入荷（入荷予定を含む）です。出庫は、他拠点への出荷と需要への出荷です。生産の入庫と材料の消費は含みません。
- 確定済みの入荷が能力を超えるときは確定数量を優先し、警告 `firm_exceeds_limit` を返します。

---

### 3.17 輸送手段 (`transport_vehicles` / `transport_vehicles.csv`)

| フィールド名 | 型 | 必須 | 説明 |
| :--- | :--- | :--- | :--- |
| `from_location`, `to_location` | `String` | **必須** | 区間 |
| `vehicle_type` | `String?` | 任意 | 車種の名前 |
| `capacity` | `f64` | **必須** | 1台に積める量 |
| `uom` | `String?` | 任意 | `capacity` の単位。区間の最初の行の単位を使う |
| `fixed_cost` | `f64` | 任意 | 1台あたりの固定費（既定 0） |
| `max_vehicles` | `i64?` | 任意 | 1週間に使える台数 |

- 区間の全品目で車を共有します。車種は1区間3種類までです。
- `milp` は台数を整数で計画します。`lp` と `highs` は端数の台数で計画し、最終計画の台数と費用は切り上げて計算します。

---

### 3.18 供給元の配分 (`sourcing_quotas` / `sourcing_quotas.csv`)

| フィールド名 | 型 | 必須 | 説明 |
| :--- | :--- | :--- | :--- |
| `type` | `String` | **必須** | `production`: 生産 / `transport`: 輸送 / `procurement`: 調達 |
| `location`, `sku` | `String` | **必須** | 供給を受ける拠点（生産なら製造拠点）と品目 |
| `from_location` | `String?` | `transport` で必須 | 出荷元の拠点コード |
| `share_pct` | `f64` | **必須** | 配分の割合。同じ品目の合計が 100 になるように換算する |
| `valid_from`, `valid_to` | `String?` | 任意 | 有効な入荷週（両端を含む）。省略した側は無期限 |
| `over_penalty`, `under_penalty` | `f64?` | 任意 | 配分を上回る・下回る1個・1週あたりのペナルティ。既定は `config.ss_violation_penalty`（欠品ペナルティの半分が上限） |

- 有効期間の中の累計で比べます。ロットのために週ごとの割合がずれても、累計が合えばペナルティは付きません。
- 守れないときは配分を崩して需要を優先します。
- `transport_routes.quota_pct` より優先します。配分のない供給元は `config.undefined_source_quota` に従います。
- `milp` では、輸送ロットのある `quota_pct` の着地もこの方式で解きます。
- 応答の `sourcing_shares` の行は、そのまま入力に使えます。

---

### 3.19 期間別のリードタイム (`lead_time_periods` / `lead_time_periods.csv`)

| フィールド名 | 型 | 必須 | 説明 |
| :--- | :--- | :--- | :--- |
| `type` | `String` | **必須** | `production`: 生産 / `transport`: 輸送 / `procurement`: 調達 |
| `location`, `sku` | `String` | **必須** | 供給を受ける拠点（生産なら製造拠点）と品目 |
| `from_location` | `String?` | `transport` で必須 | 出荷元の拠点コード |
| `valid_from`, `valid_to` | `String?` | 任意 | 有効な開始週（生産開始・出荷・発注の週、両端を含む） |
| `lead_time_weeks` | `i64` | **必須** | この期間のリードタイム。期間の外はマスタの値 |

- 同じ週に着く開始週が複数あるときは、遅いほうを使います。リードタイムが延びて何も着かない週は、新しい計画を入れられません（確定数量は残します）。
- 安全在庫の目標を求める需要の伝播には、マスタの値を使います。
- `quota_pct` で固定した着地では、1つの経路でも届かない週は、全経路の入荷が止まります。

---

### 3.20 数量別の単価 (`cost_tiers` / `cost_tiers.csv`)

| フィールド名 | 型 | 必須 | 説明 |
| :--- | :--- | :--- | :--- |
| `type` | `String` | **必須** | `production`: 生産 / `transport`: 輸送 / `procurement`: 調達 |
| `location`, `sku` | `String` | **必須** | 供給を受ける拠点（生産なら製造拠点）と品目 |
| `from_location` | `String?` | `transport` で必須 | 出荷元の拠点コード |
| `above_qty` | `f64` | **必須** | 週の数量のうち、この量を超える分に適用する（次の行の量まで） |
| `unit_cost` | `f64` | **必須** | その分の単価 |

- 最初の行の量までは通常の単価です。
- 単価が上がる設定（残業など）は、すべてのソルバーで計画に使います。下がる設定（数量割引）を計画に使うのは `milp` だけです。他のソルバーでは警告 `milp_only_setting` を返し、最終計画の費用にだけ含めます。

---

### 3.21 後継品 (`substitutions` / `substitutions.csv`)

旧品から後継品への切り替えを指定します。

| フィールド名 | 型 | 必須 | デフォルト | 説明 |
| :--- | :--- | :---: | :---: | :--- |
| `location` | `String?` | 任意 | 全拠点 | 切り替える拠点。空なら、両方の品目がある全拠点 |
| `from_sku` / `to_sku` | `String` | **必須** | - | 旧品 / 後継品 |
| `valid_from` | `String` | **必須** | - | 切り替え日（`YYYY-MM-DD`）。この日以降に始まる週から、旧品を生産・調達しない |
| `ratio` | `f64?` | 任意 | `1.0` | 旧品1個の代わりに使う後継品の数量 |
| `use_up` | `bool?` | 任意 | `true` | 旧品の残在庫を先に使い切る。`false` なら切り替え後は使わない |
| `use_up_until` | `String?` | 任意 | 計画の最後 | 旧品を使ってよい最後の週。`use_up` が `false` なら指定できない |
| `both_directions` | `bool?` | 任意 | `false` | 旧品の在庫を後継品の需要にも使う。`use_up` が `false` なら指定できない |

- 後継品は、旧品の販売需要と、部品としての使用を代替します。他拠点への輸送は代替しません。
- 旧品の確定数量は、切り替え後も残します。旧品の輸送の入荷は、使ってよい期間が終わると止まります。
- 安全在庫の目標は、切り替え後は後継品に移ります。
- A → B → C のように続けて切り替えられます。
- 代替に費用は掛かりません。代替した量は `substitution_flows` に出します。

---

### 3.22 部分計画とデプロイメント (`planning_scope` / `config.plan_mode`)

`planning_scope` は、計画する範囲を指定します。範囲の外は `facts` の数量のまま動かさず、応答の行も `edits` も変えません。CSV では `config.json` と同じフォルダに `planning_scope.json` を置きます。画面では「入力JSON編集」で指定します。

| フィールド名 | 型 | デフォルト | 説明 |
| :--- | :--- | :---: | :--- |
| `locations` / `skus` | `Vec<String>` | 全て | 計画する拠点 / 品目 |
| `week_from` / `week_to` | `String?` | 制限なし | 計画する最初と最後の週（両端を含む）。入荷・完成の週で数える |
| `external_stock` | `String` | `"consider"` | 範囲の外にある供給元の在庫。`"consider"` は在庫と確定計画の範囲で使い、`"ignore"` は必要なだけ出せるとみなす |
| `fixed_demand` | `String` | `"demand"` | 固定した計画に必要な供給の扱い。`"demand"` は普通の需要と同じ重みで満たし、`"hard"` は他の需要より優先する |

- `week_from` より前に着手・出荷・発注する分も、入荷が範囲内かどうかによらず固定します。
- 固定した計画に必要で、賄えない量は PSI の `uncovered_fixed_qty`、費用は `fixed_demand_penalty` に出します。`"ignore"` で追加した供給は `external_supply_qty` に出します。
- 固定した計画が能力や上限を超えるときは、その量までは認めます。

`config.plan_mode` を `"deployment"` にすると、生産と調達を `facts` の数量に固定し、輸送だけを計画します。輸送と調達の両方がある品目は、発注を `order_release_qty` の数量に固定し、輸送だけを変えます。`planning_scope` と一緒に使えます。

- `deployment_rule` の `"proportional"` と `"priority"` は、費用より先に欠品の合計を最小にし、次に早い週の欠品を減らします。`demand_priority: "strict"` とは同時に使えません。
- `"priority"` では、優先度の高い拠点の後の週の需要も、低い拠点の需要より先に満たします。`allocation_priority` のない拠点は最後です。
- 需要と安全在庫の目標を超えて余った供給を、下流へ押し出して配る機能はありません。

---

### 3.23 行ごとの処理の選択

`config` で全体に1つ選ぶ処理などを、マスタの行ごとに選べます。

| 項目 | テーブル | 選択肢 | 空欄のとき |
| :--- | :--- | :--- | :--- |
| `sourcing_mode` | `item_locations`（納品先） | `fixed` / `dynamic` | `config.dynamic_sourcing` |
| `expired_stock` | `item_locations` | `dispose` / `continue` | `config.expired_stock` |
| `lot_sizing` | `item_locations`、`transport_routes` | `enforce` / `ignore` | `config.constraints.lot_sizes` |
| `safety_stock_basis` | `item_locations` | `quantity` / `ratio` | `config.safety_stock_basis` |
| `holding_cost_basis` | `locations` | `ending` / `average` | `config.holding_cost_basis` |
| `usage` | `transport_routes`、`line_eligibility`、`recipes` | `auto` / `manual` | `auto` |
| `demand_policy` | `item_locations` | `lost` / `backorder` | `backorder_skus` の品目は `backorder`、ほかは `lost` |
| `prebuild_max_weeks` | `item_locations` | 0 以上の週数 | 制限なし |

- 行の値、`config`、既定の順に優先します。
- 選択肢にない値は入力エラーです。期限のない品目の `expired_stock`、経路のない品目の `sourcing_mode`、`formulation_mode: "glop"` での `sourcing_mode: "dynamic"` もエラーにします。
- `legacy_openscm_parity: true` では使えません。

**`sourcing_mode`**: 配分比率（`quota_pct`、`sourcing_quotas`）のある納品先では、比率を優先します。

**`lot_sizing`**: 輸送のロットは経路ごとに決まるので、`transport_routes` の行に指定します。`item_locations` の行の値は、生産と調達だけに使います。

**`usage: "manual"`**: 緊急時だけ使うライン、経路、製法を登録しておくための指定です。計画には使わず、欠品した品目か、その供給元（使っている経路と BOM をさかのぼった先）に該当する行があれば、警告 `manual_source_could_help` を返します。経路がすべて `manual` の納品先には、確定済みの補充数量と入荷予定だけが届きます。ほかに生産も調達の設定もなければ欠品にし、調達には置き換えません。

**`prebuild_max_weeks`**: 週末の在庫の上限は、先の `n` 週の需要と安全在庫の合計です。

- 生産能力などが足りないときも、上限を超えて早く作ることはせず、欠品にします。
- 計画期間の先の需要には、安全在庫と同じく末尾の週の平均を使います。
- 自分のロット1回分と、供給先や親品目が一度に引き取るロットの分は、上限に加えます。
- 期首在庫と確定済みの入荷は前倒しとみなさず、残っている間はその量まで認めます。
- `lp` と `highs` では、丸めで発注や生産をロットに切り上げるため、上限を超えることがあります。超えた分には欠品より高いペナルティを付け、警告 `prebuild_limit_exceeded` を返します。

---

### 3.24 追加の製法 (`recipes` / `firm_recipe_production`)

同じ拠点の同じ品目を、部材・ライン・費用の違う複数の製法で作れます。`recipe_id` のない `bom` の行が**標準の製法**、`recipes` の行が**追加の製法**です。計画は費用の安い製法を選び、能力や部材が足りないときは別の製法へ振り替えます。

`recipes`（`recipes.csv`）:

| フィールド名 | 型 | 必須 | 空欄のとき | 説明 |
| :--- | :--- | :---: | :--- | :--- |
| `location` / `sku` / `recipe_id` | `String` | **必須** | - | 製法のキー |
| `line_id` | `String?` | 任意 | 標準と同じ | 使うライン。`lines` にあるもの |
| `rate_per_hour` / `yield_rate` | `f64?` | 任意 | 標準と同じ | 生産レート / 歩留まり |
| `variable_manufacturing_cost` | `f64?` | 任意 | 標準と同じ | 1個あたりの加工費の全額（部材費を含まない） |
| `setup_cost` / `setup_time_hours` | `f64?` | 任意 | 標準と同じ | 1回の段取りの費用と時間（`milp`） |
| `min_production_qty` | `i64?` | 任意 | 品目の値 | この製法を使う週の下限。品目にも下限があれば、大きいほうを使う |
| `production_lot_size` | `i64?` | 任意 | 品目の値 | この製法のロット |
| `max_production_qty` | `i64?` | 任意 | なし | この製法の週の上限。品目の `max_production_qty` は全製法の合計に効く |
| `valid_from` / `valid_to` | `String?` | 任意 | 無期限 | 有効な生産開始週（`YYYY-MM-DD`、両端を含む） |
| `usage` | `String?` | 任意 | `"auto"` | `"manual"` の製法は計画で選ばない（[3.23](#323-行ごとの処理の選択)）。確定した生産には使える |

`firm_recipe_production`（`firm_recipe_production.csv`）: `location`、`sku`、`recipe_id`、`week_start`、`qty`（すべて必須）。

- 部材は、`bom` に `recipe_id` を付けて登録します。
- **加工費の比べ方**: 標準の製法の加工費は、品目の `cost` から部材費を引いた額に `variable_manufacturing_cost` を足した額です。`cost` がなければ、部材費を引かず `config.production_cost`（既定 5.0）に足します。追加の製法にも同じ `config.production_cost` を足すので、`variable_manufacturing_cost` の差だけで比べられます。
- **確定した生産**: 標準の製法で作るとみなします。追加の製法で作る分は `firm_recipe_production` で渡します。前回の応答の `recipe_production` をそのまま渡せます。確定していない週の行は無視します。合計が確定した生産数を超えると入力エラーです。
- リードタイムは全製法で共通です。`line_eligibility` の代替ラインは、標準の製法だけに使います。
- 部材の安全在庫など、在庫の目標は標準の製法の使用量で決めます。追加の製法だけで使う部材には、`safety_stock_qty` で目標を指定できます。
- 7対3のような製法ごとの割合は指定できません。
- 次は入力エラーです: 部材のない製法、`recipes` にない `recipe_id`、標準の製法のない品目の追加の製法、同じキーの重複、`milp` で `setup_carryover` のラインを使う品目の追加の製法、`legacy_openscm_parity: true` での使用。

---

## 4. 出力ルート構造 (`OptimizeResponsePayload`)

| フィールド名 | 型 | 説明 |
| :--- | :--- | :--- |
| `status` | `String` | `"optimal"` |
| `elapsed_ms` | `u64` | 計算所要時間（ミリ秒） |
| `facts` | `Vec<FactRow>` | 最適化された `production_qty`, `replenishment_qty`, `order_release_qty`, `production_request`, `replenishment_request` を書き戻した全ファクト行 |
| `edits` | `Vec<PlanEditRow>` | 入力から変化があったセルの差分（`location`, `sku`, `week_start` と上記5数量） |
| `bottlenecks` | `Vec<Bottleneck>` | バインドしている能力制約（`description`, `marginal_value`） |
| `line_utilizations` | `Vec<LineUtilizationRow>` | ライン×週の稼働率、使用数量・時間、`shadow_price`、品目内訳（`setup_carryover` のラインでは、段取りを始めた週に `setup_start: true`）。能力を拡張した週は稼働率が 100% を超える。使用時間と稼働率は段取り時間を含む。項目は 4.4 |
| `capacity_deviations` | `Vec<CapacityDeviationRow>` | 能力の拡張（`overtime`）、保管能力の超過（`storage_overflow`）、最低稼働の未達（`min_usage_shortfall`）。拠点・ライン・週ごとの量（`qty`、単位は `unit`）と費用（`cost`） |
| `transport_flows` | `Vec<TransportFlowRow>` | 出荷週・到着週・数量・単価・金額。着地の入荷量を、計画で使った経路に配分する（動的調達は LP の経路別輸送量、それ以外はクォータ比率。単一調達で選ばれなかった経路は 0） |
| `sku_psi_details` | `Vec<SkuPsiDetailRow>` | 拠点×品目×週の期首・入荷・需要・出荷・期末在庫（`ending_inv`）、安全在庫、欠品。LP の在庫収支と同じ式で計算する：初期ロットの期限切れ見込みは `expired_qty` として在庫から引き、計画開始前に発注した確定購買の入荷は `procurement_in_qty` に入れる。`backorder_skus` の品目は未充足を `backlog_qty`（週末時点の受注残）として翌週へ繰り越し、`shortage_qty` も受注残と同じ値になる。`max_delay_weeks` を過ぎて納入をあきらめた量は `lost_qty`。`shortage_qty` は応答で返す最終計画の欠品、`lp_shortage_qty` はロット丸めの前の解の欠品で、欠品の週がずれることがある。最大在庫を超えた量は `excess_inventory_qty`。期限切れと代替、部分計画の列は 3.5・3.21・3.22。項目は 4.5 |
| `root_causes` | `Vec<RootCauseDiagnostic>` | 欠品・安全在庫割れの原因と対策案。項目は 4.6 |
| `warnings` | `Vec<ModelWarning>` | `code`, `location?`, `sku?`, `week?`, `message` |
| `alt_line_usage` | `Vec<AltLineUsageRow>` | 代替ラインへの割当内訳（ロットに丸める前のソルバーの解。計画列には保存されない）。最終計画の内訳は `line_utilizations` |
| `recipe_production` | `Vec<RecipeProductionRow>` | 最終計画のうち追加の製法で作る分（`location`、`sku`、`recipe_id`、`week_start`、`qty`、`line_id`）。`week_start` は完成週。`production_qty` の残りは標準の製法で作る |
| `demand_fulfillment` | `Vec<DemandFulfillmentRow>` | 需要区分ごとの需要・納入（`delivered_qty`）・未納（`shortage_qty`）・あきらめた量（`lost_qty`）。区分か `max_delay_weeks` を使う品目だけ |
| `handling_loads` | `Vec<HandlingLoadRow>` | 荷役の能力か費用のある拠点の、週ごとの入庫・出庫と能力 |
| `vehicle_usage` | `Vec<VehicleUsageRow>` | 区間・出荷週・車種ごとの台数、区間の積載量、積載能力、固定費 |
| `sourcing_shares` | `Vec<SourcingShareRow>` | 供給元が2つ以上ある品目の、週ごとの供給元別の数量と割合 |
| `substitution_flows` | `Vec<SubstitutionFlowRow>` | 品目の代替。需要の品目と数量（`demand_sku`、`demand_qty`）、使った品目と数量（`used_sku`、`used_qty`）。PSI では、代替された量が `substituted_qty`、代替に使った量が `substitute_out_qty` |
| `run_stats` | `RunStats?` | 実行の記録（下記 4.2）。計画対象がないときは `null` |
| `cost_summary` | `CostSummary?` | 総コストと内訳（下記 4.1）。計画対象がないときは `null` |

### 4.1 総コストと内訳 (`cost_summary`)

| フィールド名 | 説明 |
| :--- | :--- |
| `objective` | `"cost"`（コスト最小化）または `"profit"`（利益最大化） |
| `solver_solution` | ソルバーの解（ロット丸めの前）の内訳 |
| `final_plan` | 応答で返す最終計画（ロット丸めと能力調整の後）の内訳 |

`solver_solution` と `final_plan` は同じ項目を持ちます。

| 項目 | 内容 |
| :--- | :--- |
| `total` | `operating_total` + `penalty_total` + `terminal_inventory_credit` |
| `operating_total` | `production` + `alternate_line` + `overtime` + `setup` + `procurement` + `procurement_fixed` + `transport` + `transport_fixed` + `handling` + `holding` + `storage_overflow` |
| `penalty_total` | `shortage_penalty` + `backlog_penalty` + `safety_stock_penalty` + `min_usage_penalty` + `excess_inventory_penalty` + `quota_penalty` + `shelf_life_penalty` + `fixed_demand_penalty` + `plan_stability_penalty` |
| `production` / `alternate_line` | 生産（追加の製法は、その製法の加工費） / 代替ラインで作ったことによる追加費用 |
| `overtime` / `storage_overflow` | 生産能力の拡張 / 保管能力の超過。`cost_weights` では、それぞれ `production` と `holding` の重みが掛かる |
| `min_usage_penalty` / `excess_inventory_penalty` | 最低稼働の未達 / 最大在庫と前倒しの上限の超過。`cost_weights` の対象外 |
| `setup` | 段取り費。`final_plan` では、生産のある週ごとに1回（使ったラインの数によらない）。`lines.setup_carryover` のラインでは、段取りを始めるごとに1回。`solver_solution` では MILP だけが計上する |
| `procurement` / `transport` / `holding` | 調達 / 輸送 / 在庫保管 |
| `procurement_fixed` | 発注の固定費。`final_plan` では発注のある週ごとに1回。`solver_solution` では MILP だけが計上する。`cost_weights` では `procurement` の重みが掛かる |
| `transport_fixed` / `handling` | 輸送手段の固定費 / 荷役の費用。`cost_weights` では `transport` の重みが掛かる |
| `quota_penalty` | 供給元の配分（`sourcing_quotas`）からのずれ。`cost_weights` の対象外 |
| `shelf_life_penalty` | 期限を過ぎた在庫。`"dispose"` では廃棄した量、`"continue"` では超過1個・1週ごと。期首ロットの失効分は含まない。`cost_weights` の対象外 |
| `fixed_demand_penalty` | 固定した計画に必要で、賄えなかった量。`cost_weights` の対象外 |
| `shortage_penalty` | 欠品。受注残の品目は、最終週に残った分と、納入をあきらめた分。利益最大化では失った純売上 |
| `backlog_penalty` / `safety_stock_penalty` / `plan_stability_penalty` | 受注残の繰り越し / 安全在庫の未達 / 前回計画からの変更 |
| `terminal_inventory_credit` | 期末在庫の評価額（0 以下） |

- 単位は、マスタの単価と同じです。金額として読めるのは、単価を設定した項目だけです。未設定の単価は `config` の既定値で計算します。ペナルティは計画の重みで、実際の支出ではありません。
- 欠品の数量は、`final_plan` では `sku_psi_details.shortage_qty`、`solver_solution` では `lp_shortage_qty` に対応します（後者は小数第2位に丸めた値）。
- 代替ラインの最終計画の費用は、ソルバーが決めた割当をもとに計算します。丸めで増えた分は、主ラインの能力に収まらないときだけ代替ラインに割り当てます。
- 売上と利益の金額は出力しません。
- `cost_tiers` の単価の差は、`production`・`transport`・`procurement` に含まれます。

### 4.2 実行の記録 (`run_stats`)

| フィールド名 | 説明 |
| :--- | :--- |
| `run_id` | 実行の番号。ログと、サーバの `X-Run-Id` と同じ |
| `solver` / `solver_status` | 使ったソルバーと、その終了状態（`optimal`、`time_limit`、`feasible` など） |
| `time_limit_reached` | `milp` または `highs` を制限時間で打ち切った。計画に改善の余地がある |
| `mip_gap` | MILP の解と理論上の最良値との差（0.01 は 1%）。LP では `null` |
| `solves` | ソルバーを呼んだ回数 |
| `variables` / `integer_variables` / `constraints` | 変数・整数変数・制約の数 |
| `formulation_ms` / `solve_ms` / `postprocess_ms` | モデル作成・求解・後処理の時間（ミリ秒） |
| `peak_memory_mb` | プロセスが起動してから使ったメモリの最大値。サーバでは他の実行の分も含む |

### 4.3 警告 (`warnings`)

| 警告 `code` | 内容 |
| :--- | :--- |
| `supplier_pair_missing_in_facts` | 供給元の計画行がなく、期首在庫と入荷予定だけを供給にした |
| `firm_qty_not_feasible` | 確定数量を満たせないため緩和して解いた |
| `procurement_clipped_to_capacity` | ロットに切り上げた発注が週間調達能力を超えるため、減らした |
| `firm_exceeds_limit` | 確定数量が上限（`quantity_limits`、輸送能力、最大ロット、休業週、荷役能力、変動幅）を超えるため、確定数量を優先した |
| `milp_only_setting` | 固定の材料消費、発注の固定費、下がる単価（`cost_tiers`）、段取りの引き継ぎ（`setup_carryover`）のどれかが設定されているが、LP のソルバーなので計画に使っていない |
| `setup_item_not_on_line` | `lines.setup_item` の品目をそのラインで生産しないため、どの品目にも最初の段取りを計上した |
| `cheaper_route_not_used` | リードタイムが最短の経路だけを使っているが、より安い経路がある。`dynamic_sourcing` を `true` に、またはその品目の `sourcing_mode` を `"dynamic"` にすると費用で選ぶ |
| `manual_source_could_help` | 欠品した品目か、その供給元（経路と BOM の上流）に、`usage: "manual"` の経路、代替ライン、追加の製法のどれかがある。`location` と `sku` はその行の納品先または生産拠点と品目。使えば必ず減るとは限らない（計算し直して確かめてはいない） |
| `prebuild_limit_exceeded` | 確定数量やロットの丸めのために、在庫が `prebuild_max_weeks` の上限を超えた |
| `class_factor_ignored` | 利益最大化のため、需要区分の `shortage_penalty_factor` を使っていない |
| `quota_not_applied` / `lead_time_not_applied` / `cost_tier_not_applied` | 対象の生産・経路・調達が計画にないため、行を無視した |
| `bom_not_valid` | 生産開始週に有効な `bom` の行がなく、追加の製法も使えない週があり、その週は生産しない計画にした。品目ごとに1件で、`week` は最初の完成週 |
| `firm_production_without_bom` | 確定した生産の開始週に有効な `bom` の行がない。数量は残し、部材の消費は計上していない |
| `safety_stock_capped` | 安全在庫の目標が最大在庫を超えるため、最大在庫まで下げた |
| `limit_not_met` | 確定数量やロット、能力や材料の不足のために、在庫・総入庫・輸送量・荷役・台数の上限、または総入庫・変動幅の下限を守れなかった |
| `limit_not_applied` | 対象が計画にない、または日付が計画週の開始日でないため、上限や休業の行を無視した |
| `uom_factor_missing` | 輸送能力の単位の換算係数がなく、1 個を 1 単位として数えた |
| `firm_draw_exceeds_supply` | 確定した引当が供給を超える |
| `fixed_quantity_without_source` | 計画の対象外に固定した数量に、対応する生産・輸送・調達の設定がない |
| `alt_line_split_not_persisted` | 代替ラインの内訳は計画列に保存されない。最終計画の内訳は `line_utilizations`、丸める前の割当は `alt_line_usage` |
| `recipe_split_not_persisted` | 追加の製法で作る数量は計画列に保存されない。内訳は `recipe_production` |
| `lane_split_not_persisted` | 輸送ルートの内訳は計画列に保存されない |
| `missing_cost_master` | 利益最大化で必要な項目がなく、既定値で代用した |
| `mixed_cost_basis` | BOM の親子で `variable_cost` と `cost` が混在している |
| `terminal_value_capped` | 期末在庫評価額を上限に丸めた |
| `shortage_penalty_below_safety_stock` | 品目の `shortage_penalty` が `ss_violation_penalty` より小さく、需要より安全在庫が優先されることがある |

---

### 4.4 ライン別の稼働率 (`line_utilizations`)

| フィールド名 | 説明 |
| :--- | :--- |
| `location` / `line_id` / `week_start` | 拠点、ライン、週 |
| `capacity_mode` | 稼働率の基準。`"hours"`（時間）または `"quantity"`（数量） |
| `used_quantity` / `max_capacity_quantity` | このラインで作る数量 / 数量の能力 |
| `used_hours` / `available_hours` | 使用時間（生産と段取り） / 稼働可能時間 |
| `setup_hours` | 使用時間のうち段取りの時間 |
| `utilization_pct` | 稼働率（%）。段取り時間を含む |
| `is_bottleneck` | 能力の上限に達している |
| `shadow_price` | 能力を1単位増やしたときの目的関数の変化の大きさ |
| `sku_breakdown` | 品目・製法別の `production_qty`、`recipe_id`（追加の製法のときだけ出力）、`used_hours`、`setup_hours`（段取り時間があるときだけ出力）、`share_pct`（能力に占める割合。段取り時間を含む）、`setup_start`、`alternate`（このラインがその品目の代替ラインなら `true`。`setup_start` と `alternate` は `true` のときだけ出力） |

代替ラインで作る分は、主ラインではなく代替ラインの行に入ります。使用時間と稼働率は `efficiency_rate` で割り増すので、数量の基準でも `used_quantity / max_capacity_quantity` より高くなります。

段取り時間は、計画が能力から引いた分だけを数えます。`milp` 以外のソルバー、確定数量の生産、`discrete_weeks.setups` より先の週では数えません。数量の基準のラインでは、段取り時間も稼働率に含めるため、`used_quantity` が上限より少なくても稼働率が 100% になることがあります。`legacy_openscm_parity: true` では、丸めの後の能力調整に段取り時間を含めないため、段取り時間を含む稼働率が 100% を超えることがあります。

### 4.5 PSI 明細 (`sku_psi_details`)

| フィールド名 | 説明 |
| :--- | :--- |
| `opening_inv` / `ending_inv` | 期首在庫 / 期末在庫 |
| `production_qty` / `transport_in_qty` / `procurement_in_qty` / `scheduled_receipt_qty` | 生産、輸送、調達、入荷予定による入庫 |
| `order_release_qty` | その週に出す発注量 |
| `sales_demand_qty` / `bom_demand_qty` / `transport_out_qty` | 販売需要、親品目の生産での消費、他拠点への出荷 |
| `safety_stock_target` / `safety_stock_deficit` | 安全在庫の目標 / 不足 |
| `can_produce` / `can_replenish` / `can_procure` | 生産、拠点間の補充、外部調達ができるか |
| `line_id` | 主ライン |

### 4.6 原因診断 (`root_causes`)

| フィールド名 | 説明 |
| :--- | :--- |
| `issue_type` / `severity` | `"shortage"`（欠品）は `"critical"`、`"safety_stock_deficit"`（安全在庫割れ）は `"warning"` |
| `shortage_qty` / `ss_deficit_qty` | 欠品量 / 安全在庫の不足量 |
| `primary_cause` / `narrative` | 主因 / 説明文 |
| `factors` | 原因をたどった順の一覧。`step`、`category`、対象（`location`、`target_id`、`week_start`）、`summary`、数値（`metric_label`、`metric_value`、`limit_value`） |
| `actions` | 対策案。`action_type`、`label`、`description`、対象（`target_location`、`target_id`、`week_start`）、増やす量 `recommended_delta`、変更後の値 `new_value` |

## 追加の入力テーブルと互換性

### 代替ライン (`line_eligibility`)

| フィールド名 | 型 | 必須 | 説明 |
| :--- | :--- | :---: | :--- |
| `location` / `sku` / `line_id` | `String` | **必須** | 品目が使える代替ライン |
| `efficiency_rate` | `f64?` | 任意 | 効率（既定 1.0）。高い順に優先 |
| `usage` | `String?` | 任意 | `"auto"`（既定）/ `"manual"`。`"manual"` のラインは計画に使わない（[3.23](#323-行ごとの処理の選択)） |

### 単位換算 (`uom_factors`)

| フィールド名 | 型 | 必須 | 説明 |
| :--- | :--- | :---: | :--- |
| `sku` / `uom` | `String` | **必須** | 品目と保管単位 |
| `factor` | `f64` | **必須** | 1 保管単位 = `factor` 基本単位 |

### 期首ロット (`init_lots`)

| フィールド名 | 型 | 必須 | 説明 |
| :--- | :--- | :---: | :--- |
| `location` / `sku` | `String` | **必須** | 拠点と品目 |
| `qty` | `f64` | **必須** | ロット数量。`init_inventory` がないペアは合計が期首在庫になる |
| `expiry_week` | `String?` | 任意 | 失効する週 |

**既存入力への影響**: `holding_cost_rate` は年率（週次係数は rate/52）。BOM 係数に親の歩留まりを反映（1 超は 1 とみなす）。拠点能力の行は、未割当の生産ペアがある拠点の全生産ペアを対象にする。計画行がない供給元はゴーストペアとして扱う。

## MILP バックエンド（`config.solver = "milp"`）

- `solver`: `"lp"`（既定。Clarabel、双対値あり）、`"highs"`（HiGHS 単体法 LP。openSCM と同じ頂点解、双対値あり）、`"milp"`（HiGHS 分枝限定法）。
- `milp_time_limit_secs`（既定 60）: HiGHS の時間制限。時間内の最良解を返す（`status` は `"optimal"` のまま。打ち切ったかどうかは `run_stats.time_limit_reached`、最良値との差は `run_stats.mip_gap` で分かる）。実行可能解が1つも見つからなければエラー（`highs` も同じ）。
- `milp_relative_gap`（既定 0.005）: 相対ギャップ。
- ロット整数 `Z`（`production_lot_size` / `shipping_lot_size` / `purchase_lot_size`）、最小バッチ・セットアップの binary `Y`（`min_*_qty` / `setup_cost` / `setup_time_hours` / `fixed_quantity` / `fixed_procurement_cost`）を追加する。整数にする週は `discrete_weeks` で限定できる。輸送ロットは、動的調達では経路ごと、単一調達では選ばれた経路に付ける。クォータの着地は、ペナルティ付きの配分（3.18）として解き、経路ごとのロットを守る。確定セルには付けない。
- MILP には双対値が無いため、`bottlenecks` はほぼ満杯の行を `marginal_value = 1.0` で返す。
- ビルドには cmake・C++ コンパイラ（MinGW）・libclang が必要（`highs-sys`）。Windows(gnu) では実行時に `libstdc++-6.dll` / `libgcc_s_seh-1.dll` / `libwinpthread-1.dll` を実行ファイルと同じフォルダに置く。

## BOM 有効期間（`bom[].valid_from` / `valid_to`）

- ISO 日付（`YYYY-MM-DD`、両端含む）。省略した側は無期限。
- 親の完成週 `tp` に対し、着手週 `weeks[max(0, tp - production_lt)]` が範囲内の行だけを有効とする（在庫収支・需要伝播・供給原価・後処理の全てで同じ判定）。
- 追加の製法（`recipes`）の部材にも同じ判定を使い、`recipes` の期間とあわせて製法ごとに使える週を決める。標準の製法が使えない週も、追加の製法が使えれば生産する。
- 使える製法が1つもない週に着手する生産は計画しない（警告 `bom_not_valid`）。確定した数量は残す（警告 `firm_production_without_bom`）。`legacy_openscm_parity: true` では、openSCM と同じく部材を消費せずに生産する。
- `rate_per_hour` と `yield_rate` も、着手週に有効な行の値を使う。有効な行に値がなければ、BOM の最初の行の値を使う。供給原価の計算には、BOM の最初の行の値を使う。

## 確定セルと後処理

- 確定セル（`is_fixed` / フェンス内 / 確定購買）は輸送クリップ・BOM 親生産クリップ・過剰在庫クリップのいずれでも削らない。確定した引当が供給を超える場合は `firm_draw_exceeds_supply` 警告を返す。
