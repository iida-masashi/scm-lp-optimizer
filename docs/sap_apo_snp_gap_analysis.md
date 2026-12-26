# SAP APO SNP オプティマイザとの機能比較

## 1. 結論

`scm-lp-optimizer` は、多段階の在庫収支、BOM、リードタイム、ライン能力、保管能力、安全在庫、欠品コスト、生産ロットと段取りを扱えます。SNP オプティマイザの中核にあたる部分は備わっています。

需要の優先順位、供給元の配分、荷役と輸送手段、期間別の条件、有効期限、製品の後継、部分計画にも対応しています。比較した50項目の内訳は、対応 37、一部 10、なし 3 です。

残る不足は次の2つに集中しています。

1. **段取りの順序**: 品目の順番で変わる段取りの費用と時間は扱えません。
2. **規模と計画の種類**: 集約と日次の計画はありません。デプロイメントは、余った供給を下流へ押し出す配分に対応していません。

比較の過程で見つかった既存機能の不具合は修正しました（[4章](#4-修正した不具合)）。

## 2. 比較の前提

- `AOG_APO_704.pdf` は SAP APO 7.0 EHP4 の**運用ガイド**です。監視、ログ、起動停止、バックアップを扱い、オプティマイザの目的関数や制約は説明していません。
- そのため、機能の比較は SAP Help Portal の公開文書で行いました（5章の「出典」は各ページへのリンク）。PDF とは運用機能を比較しています（[6章](#6-運用機能の比較pdf-との比較)）。
- ヘルプの収録リリースは EHP1・EHP2 などで、PDF の EHP4 とは一致しません。
- モデル全体の数式は公開されていないため、比較は機能の有無と扱い方に限ります。入力データの構造は [Optimization Input Log][sap-23] で確認できます。
- 本ツール側は、ソースの読解と、サンプルを変形した実行で確認しました。

判定: **対応** / **一部**（条件や粒度に制限がある） / **なし**

項目番号のリンク先は、対応する GitHub Issue です。

## 3. scm-lp-optimizer の処理

| 段階 | 内容 | 実装 |
| :--- | :--- | :--- |
| 1. 前処理 | 週次軸の検証、供給元の決定、下流需要の伝播、安全在庫目標の計算 | `graph.rs`、`lp_model/builder.rs` |
| 2. 定式化 | 拠点×品目×週ごとに生産 P、補充 R、在庫 I、欠品 U、発注 E、安全在庫不足 SS を変数にする | `lp_model/formulator.rs`、`objective.rs`、`balance.rs`、`capacity.rs`、`routes.rs`、`cost.rs`、`limits/`、`soft.rs`、`discrete.rs`、`carryover.rs`、`demand.rs`、`sourcing.rs`、`logistics.rs`、`periods.rs`、`tiers.rs`、`shelf_life.rs`、`substitution.rs`、`freeze.rs` |
| 3. 求解 | Clarabel 内点法（既定）、HiGHS 単体法、HiGHS MILP | `solver_clarabel.rs`、`solver_highs.rs`、`milp.rs` |
| 4. 後処理 | ロット丸め（調達能力を含む） → 生産能力 → 上流供給 → 過剰在庫 → 週別の上限の順に調整 | `postprocess/` |
| 5. 分析 | 総コストと内訳、稼働率、輸送量、PSI、需要区分別の充足、荷役、台数、配分、欠品の原因と対策案 | `analytics/`、`qa.rs` |

確定セルが原因で実行不能になった場合は、確定数量を緩めて1回だけ解き直します（`lib.rs` の `solve_with_firm_relaxation`）。

## 4. 修正した不具合

比較の過程で見つかった3件と、関連する1件です。いずれも修正し、再現テストを `tests/route_lots_and_caps_test.rs` に追加しました。`legacy_openscm_parity: true` では openSCM と同じ動作を保つため、修正前の動作のままです。

### 4.1 `quota_pct` と `dynamic_sourcing` の併用

配分比率の指定が1つでもあると、モデル全体で経路別の輸送変数 `TR` が作られず、無関係な着地の動的調達まで単一経路に戻っていました。`TR` を使うかどうかを着地ごとに決めるようにしました。配分の着地は、従来どおり比率で固定します。

| 条件（2工場 → DC-EAST、`dynamic_sourcing: true`） | 欠品合計（修正前） | 欠品合計（修正後） |
| :--- | ---: | ---: |
| 配分比率の指定なし | 0 | 0 |
| 別の着地 DC-WEST（週需要 1）だけに 50:50 の配分を追加 | 226.5 | 1.0 |

### 4.2 経路別の輸送ロット

`min_shipping_qty` と `shipping_lot_size` が着地ごとに1組しか保持されず、最後に読んだ経路の値で上書きされていました。経路ごとに保持し、丸め、供給に合わせた削減、MILP のロット制約のどれにも、その経路の値を使います。単一調達では、選ばれた経路の値を使います。

| 入力（MILP、動的調達） | 修正前（A / B） | 修正後（A / B） |
| :--- | :--- | :--- |
| A のロット 100、B のロット 7 | 毎週 60 / 10 | 100 の倍数 / 7 の倍数 |
| A のロット 7、B のロット 100 | 80 / 20 など | 7 の倍数 / 100 の倍数 |

配分の着地では、`lp` と `highs` は輸送ロットを後処理で丸めるため、週ごとの比率が指定からずれます。`milp` は経路ごとのロットを守り、比率はペナルティ付きの目標として累計で合わせます。ロット 20 と 7 の 50:50 のように、比率とロットを同時に厳密に守ると合計が 280 の倍数に限られるためです。

### 4.3 ロット丸め後の調達能力

`lp` と `highs` では、発注量をロットに切り上げた結果、`weekly_procurement_capacity` を超えることがありました。能力に収まるロット数まで減らし、警告 `procurement_clipped_to_capacity` を出します。その材料を使う生産と出荷も連動して減らします。確定した発注は減らしません。

| ソルバー（能力 50／週、発注ロット 20） | 修正前 | 修正後 |
| :--- | :--- | :--- |
| `lp`、`highs` | 60、60、60、0 | 40、40、40、0 |
| `milp` | 40、40、40、0 | 40、40、40、0 |

### 4.4 MILP の動的調達で、2番目の供給元がほぼ1ロットに制限される

MILP は計算を速くするため、生産量などに理論上の上限を設けています。その計算が単一調達で選ばれる経路だけを見ていたため、他の供給元の生産が週1ロット程度に抑えられていました。動的調達の全経路を計算に含めました。

## 5. 機能比較

### 5.1 供給元と輸送

| # | SAP SNP オプティマイザ | 判定 | scm-lp-optimizer | 出典 |
| :--- | :--- | :---: | :--- | :--- |
| [A1](https://github.com/iida-masashi/scm-lp-optimizer/issues/3) | 供給元をコストで選ぶ | 一部 | `dynamic_sourcing: true`（品目ごとには `sourcing_mode`）で LP が費用から選ぶ。既定では求解前に「リードタイムが短い順、次に輸送費が安い順」で1経路に絞り（`builder.rs` の `build_transport_graph`）、より安い経路があれば警告 `cheaper_route_not_used` を返す。LT1・単価50 と LT2・単価0.5 の比較では、既定は全量 310 を高い経路で輸送し、`true` では 250 を安い経路に回した | [Source Determination (Optimizer)][sap-09] |
| [A2](https://github.com/iida-masashi/scm-lp-optimizer/issues/4) | 複数の PPM/PDS（製法）から選ぶ | 対応 | `recipes` と `bom.recipe_id` で、部材・ライン・費用・ロットの違う製法を登録する。リードタイムは全製法で共通、製法ごとの割合指定はない | [Source Determination (Optimizer)][sap-09] |
| A3 | 代替資源 | 対応 | `line_eligibility`（効率差を考慮、`capacity.rs` の `add_alt_line_vars`） | [Optimization-Based Planning][sap-01] |
| [A4](https://github.com/iida-masashi/scm-lp-optimizer/issues/5) | 輸送能力 | 対応 | `transport_capacities`。区間と週ごとに、複数品目の合計を単位換算して制限する（`limits/read.rs`） | [Optimization-Based Planning][sap-01] |
| [A5](https://github.com/iida-masashi/scm-lp-optimizer/issues/6) | 荷役の能力とコスト | 対応 | `handling_capacities` で入庫と出庫の合計を週別に制限し、拠点の `inbound_handling_cost` と `outbound_handling_cost` を費用に含める。生産の入庫は数えない | [Optimization-Based Planning][sap-01] |
| [A6](https://github.com/iida-masashi/scm-lp-optimizer/issues/7) | 輸送手段の固定費と整数台数 | 対応 | `transport_vehicles`。区間ごとに3車種まで、積載量・固定費・最大台数を指定する。台数を整数で計画するのは MILP で、LP は最終計画で切り上げる | [Lot Size Planning][sap-03] |
| [A7](https://github.com/iida-masashi/scm-lp-optimizer/issues/8) | 配分比率（期間別、ソフト、内製・外部調達も対象） | 対応 | `sourcing_quotas`。生産・輸送・調達の割合を期間別に指定し、累計のずれにペナルティを付ける。比率を固定する `quota_pct` も使える | [Consideration of Incoming Quota Arrangements][sap-08] |
| [A8](https://github.com/iida-masashi/scm-lp-optimizer/issues/9) | 最適化結果から配分比率を作る | 対応 | `sourcing_shares` に週ごとの実績の割合を出す。そのまま `sourcing_quotas` として入力できる | [Running the Optimizer in the Background][sap-14] |

### 5.2 能力・在庫・期間別の制約

| # | SAP SNP オプティマイザ | 判定 | scm-lp-optimizer | 出典 |
| :--- | :--- | :---: | :--- | :--- |
| B1 | 生産能力 | 対応 | 時間または数量。週別の上書きも可 | [Optimization-Based Planning][sap-01] |
| B2 | 保管能力（複数製品の合計） | 対応 | `max_storage_capacity`、単位換算あり（`capacity.rs` の `push_storage_rows`） | [Stock Planning][sap-06] |
| [B3](https://github.com/iida-masashi/scm-lp-optimizer/issues/10) | ペナルティ付きの能力拡張（標準能力と拡張能力） | 一部 | ラインは `overtime_cost` と `max_overtime`、保管は `storage_overflow_cost` と `max_storage_overflow` で、費用を払って能力を拡張する。単価がなければ能力は必ず守る。輸送と荷役は拡張できず、単価と上限は全週で同じ | [Optimization-Based Planning][sap-01]、[Comparison of the Planning Methods][sap-18] |
| [B4](https://github.com/iida-masashi/scm-lp-optimizer/issues/11) | 生産資源の最低稼働 | 対応 | ラインの `min_usage` と `min_usage_penalty`。未達の量は `capacity_deviations` に出す。段取り時間は含まない | [Comparison of the Planning Methods][sap-18] |
| [B5](https://github.com/iida-masashi/scm-lp-optimizer/issues/12) | 製品別の最大在庫（ソフト） | 対応 | `max_inventory_qty` と `excess_inventory_penalty`。必ず守る上限は `quantity_limits` の `inventory` で週別に指定する | [Stock Planning][sap-06] |
| [B6](https://github.com/iida-masashi/scm-lp-optimizer/issues/13) | 期間別の上限（調達、生産、輸送、在庫、総入庫） | 対応 | `quantity_limits` で5種類の上限を週別に指定できる。在庫と総入庫は下限（ソフト）も指定できる。上限は必ず守る（`limits/read.rs`） | [Definition of Time-Based Constraints in Interactive Planning][sap-07] |
| [B7](https://github.com/iida-masashi/scm-lp-optimizer/issues/14) | 安全在庫（ソフト） | 一部 | 供給週数か数量（`safety_stock_qty`）で指定し、両方あれば大きいほうを使う。品目別のペナルティと、割合での評価（`safety_stock_basis: ratio`）を選べる。週別のペナルティは指定できない | [Stock Planning][sap-06] |
| [B8](https://github.com/iida-masashi/scm-lp-optimizer/issues/15) | 保管コストの計算基準（平均在庫か期末在庫か） | 対応 | `holding_cost_basis` で期末在庫と平均在庫を選ぶ | [Stock Planning][sap-06] |
| [B9](https://github.com/iida-masashi/scm-lp-optimizer/issues/16) | 有効期限 | 対応 | `shelf_life_weeks`。生産・入荷した分にも期限を付け、過ぎた在庫は廃棄するか、ペナルティを払って使い続ける（`expired_stock`）。ロットは追跡せず、古い在庫から使うとみなす | [Stock Planning][sap-06] |
| [B10](https://github.com/iida-masashi/scm-lp-optimizer/issues/17) | 期間によって変わる生産パラメータ | 対応 | BOM の員数・スクラップ率・生産レート・歩留まりは有効期間で、リードタイムは `lead_time_periods` で変えられる。原価の計算と安全在庫の目標には固定値を使う | [Comparison of the Planning Methods][sap-18] |
| [B11](https://github.com/iida-masashi/scm-lp-optimizer/issues/18) | 制約ごとの有効・無効の切り替え | 対応 | `config.constraints` で、生産・保管・調達・輸送能力、週別の能力、数量の上下限、ロット、有効期限、休業週を個別に外せる | [Optimization Profiles][sap-11] |
| [B12](https://github.com/iida-masashi/scm-lp-optimizer/issues/49) | 入庫・出庫の処理時間 | 対応 | `goods_receipt_days` と `goods_issue_days`。週単位の計画なので、両端の日数を合計し、週に切り上げてリードタイムに加える | [Optimization Input Log][sap-23] |
| [B13](https://github.com/iida-masashi/scm-lp-optimizer/issues/50) | 拠点と輸送のカレンダー | 一部 | `calendar_closures` で、出荷・入荷・輸送を休む週を指定できる。日単位の休業は扱えず、休業週をまたぐリードタイムも延びない | [Configuring Master Data for the Optimizer][sap-21]、[Optimization Input Log][sap-23] |

### 5.3 ロット・段取り・コスト

| # | SAP SNP オプティマイザ | 判定 | scm-lp-optimizer | 出典 |
| :--- | :--- | :---: | :--- | :--- |
| C1 | 生産の最小ロット・整数ロット | 対応 | MILP で厳密に扱う。LP では後処理で丸める | [Lot Size Planning][sap-03] |
| [C2](https://github.com/iida-masashi/scm-lp-optimizer/issues/19) | 生産・輸送の最大ロット | 対応 | `max_production_qty` と `max_shipping_qty`。1週間の合計の上限として扱う | [Lot Size Planning][sap-03] |
| [C3](https://github.com/iida-masashi/scm-lp-optimizer/issues/20) | 輸送の最小ロット・整数ロット | 対応 | 経路ごとに MILP で厳密に扱う。配分の着地では、ロットを守って比率をペナルティ付きの目標にする（[4.2](#42-経路別の輸送ロット)）。LP では後処理で丸める | [Lot Size Planning][sap-03] |
| [C4](https://github.com/iida-masashi/scm-lp-optimizer/issues/21) | 段取り費・固定の資源消費 | 対応 | MILP の `setup_cost` と `setup_time_hours`。段取り時間は、主ラインと代替ラインのうち使ったラインごとに計上する。段取り費は品目と週ごとに1回 | [Lot Size Planning][sap-03] |
| [C5](https://github.com/iida-masashi/scm-lp-optimizer/issues/22) | 固定の材料消費 | 対応 | `bom.fixed_quantity`。生産する週ごとに1回消費する（MILP のみ） | [Optimization-Based Planning][sap-01] |
| [C6](https://github.com/iida-masashi/scm-lp-optimizer/issues/23) | 期間またぎロット（段取り状態の引き継ぎ） | 対応 | ラインの `setup_carryover`（MILP のみ）。段取りの費用・時間・材料消費は引き継ぐ間に1回、最小数量とロットは全週の合計に適用する。開始できる段取りはラインと週ごとに1回 | [Cross-Period Lot Size Planning][sap-04] |
| [C7](https://github.com/iida-masashi/scm-lp-optimizer/issues/24) | 段取り順序依存 | なし | 段取りマトリクスがない | [Sequence-Dependent Lot-Size Planning][sap-05] |
| [C8](https://github.com/iida-masashi/scm-lp-optimizer/issues/25) | 区分線形コスト（残業、数量割引） | 対応 | `cost_tiers` で週の数量の区間ごとに単価を変える。上がる単価は全ソルバー、下がる単価（数量割引）は MILP が計画に使う | [Optimization-Based Planning][sap-01] |
| [C9](https://github.com/iida-masashi/scm-lp-optimizer/issues/26) | 固定調達費 | 対応 | `item_locations.fixed_procurement_cost`。発注する週ごとに1回かかる（MILP のみ） | [Lot Size Planning][sap-03] |
| [C10](https://github.com/iida-masashi/scm-lp-optimizer/issues/27) | 制約ごとの離散化期間 | 対応 | `config.discrete_weeks` で、生産ロット、段取りと最小数量、輸送、調達の4項目別に週数を指定する | [Lot Size Planning][sap-03] |
| [C11](https://github.com/iida-masashi/scm-lp-optimizer/issues/28) | コスト種別ごとの重み | 対応 | `config.cost_weights` で8種別の重みを指定する | [Optimization Profiles][sap-11] |
| [C12](https://github.com/iida-masashi/scm-lp-optimizer/issues/29) | コストの自動生成 | 一部 | 未設定の単価を既定値で補い、安全在庫ペナルティを自動調整する。業務目標からの生成はない | [Automatic Cost Generation][sap-15] |

### 5.4 需要と計画の安定

| # | SAP SNP オプティマイザ | 判定 | scm-lp-optimizer | 出典 |
| :--- | :--- | :---: | :--- | :--- |
| [D1](https://github.com/iida-masashi/scm-lp-optimizer/issues/30) | 需要クラス（受注、修正予測、予測）の優先順位 | 対応 | `demand_classes` と `demand_details`。区分ごとの優先順位（`demand_priority: strict`）か、ペナルティの倍率で優先する | [Optimization-Based Planning][sap-01] |
| [D2](https://github.com/iida-masashi/scm-lp-optimizer/issues/31) | 製品別の未納ペナルティ | 対応 | 拠点×品目の `shortage_penalty`（コスト最小化のみ。利益最大化では販売単価を使う） | [Prioritization of Customer Demands and Demands with High Volume][sap-10] |
| [D3](https://github.com/iida-masashi/scm-lp-optimizer/issues/32) | 顧客・大口需要の優先（グループ別、数量区間別のペナルティ） | 対応 | 需要区分を顧客グループとして使い、`above_qty` で数量の区間ごとにペナルティの倍率を変えられる。拠点単位の `allocation_priority` も使える | [Prioritization of Customer Demands and Demands with High Volume][sap-10] |
| [D4](https://github.com/iida-masashi/scm-lp-optimizer/issues/33) | 納期遅延（ペナルティと最大遅延） | 対応 | `backorder_skus` の品目に、拠点×品目別の `backlog_penalty_per_week` と `max_delay_weeks` を指定できる。期限を過ぎた分は `lost_qty` に出す | [Prioritization of Customer Demands and Demands with High Volume][sap-10]、[Automatic Cost Generation][sap-15] |
| D5 | 利益の最大化 | 対応 | `profit_maximization` | [Prioritization of Customer Demands and Demands with High Volume][sap-10] |
| [D6](https://github.com/iida-masashi/scm-lp-optimizer/issues/34) | 前回計画からの変動幅の制限（期間で変えられる） | 対応 | `plan_change_limits` で、生産・補充・発注の増減の幅を週の範囲ごとに制限する。`plan_stability_lambda` による一律のペナルティと、確定期間の固定もある | [Optimization Profiles][sap-11] |
| [D7](https://github.com/iida-masashi/scm-lp-optimizer/issues/35) | 製品の後継・終売（1:1） | 対応 | `substitutions`。切り替え日、旧品の使い切りとその期限、数量の比率、両方向の代替を指定できる。連続した切り替えにも対応する | [Comparison of the Planning Methods][sap-18] |
| [D8](https://github.com/iida-masashi/scm-lp-optimizer/issues/36) | 部分計画（対象外の供給元在庫、確定オーダーの扱い） | 対応 | `planning_scope` で拠点・品目・週の範囲を絞る。対象外の供給元の在庫を考慮するか、固定した計画の必要量を必ず満たすかを選べる | [Optimization-Based Planning][sap-01] |

### 5.5 規模・解法・結果

| # | SAP SNP オプティマイザ | 判定 | scm-lp-optimizer | 出典 |
| :--- | :--- | :---: | :--- | :--- |
| E1 | LP 解法の選択（主単体、双対単体、内点） | 対応 | 内点法と単体法を選べる。主と双対の指定はない | [Optimization-Based Planning][sap-01] |
| [E2](https://github.com/iida-masashi/scm-lp-optimizer/issues/37) | 時間・製品・資源による分解 | 一部 | `config.time_decomposition` で、MILP の整数を期間ごと、品目のまとまりごとに決める。利用者が製品や資源の分け方を指定する機能はない | [Decomposition][sap-02] |
| [E3](https://github.com/iida-masashi/scm-lp-optimizer/issues/38) | 集約計画と展開 | なし | 製品・拠点の階層がない | [Aggregated Planning][sap-19] |
| [E4](https://github.com/iida-masashi/scm-lp-optimizer/issues/39) | 週以外のバケット（日次など） | なし | 7日間隔以外は入力エラー（`graph.rs` の `assert_uniform_weekly_axis`） | [Explanation of the Optimization Results][sap-17] |
| [E5](https://github.com/iida-masashi/scm-lp-optimizer/issues/40) | 並列処理 | 一部 | `highs_threads` で HiGHS のスレッド数を指定できる（計測した規模では安定した効果はない）。1つの計画を分割して並列に解く機能はない | [Optimization Profiles][sap-11] |
| [E6](https://github.com/iida-masashi/scm-lp-optimizer/issues/41) | 総コストと内訳 | 対応 | `cost_summary`。ソルバーの解と最終計画の両方の内訳を出力する | [Resulting Costs of Optimization][sap-16] |
| [E7](https://github.com/iida-masashi/scm-lp-optimizer/issues/42) | 未納・安全在庫不足の原因説明と対策案 | 一部 | 確定期間、ライン、リードタイム、部材、調達能力、輸送能力、荷役、数量の上限、休業週と、欠品ペナルティが供給コストより低いことを原因として示し、対策案も出す。ペナルティが低いことの判定は、安全在庫の不足には行わない | [Explanation of the Optimization Results][sap-17] |
| [E8](https://github.com/iida-masashi/scm-lp-optimizer/issues/43) | デプロイメントの最適化（確定した供給の再配分） | 一部 | `plan_mode: deployment` で生産と調達を固定し、輸送だけを計画する。不足時の分け方は、費用、需要に比例、拠点の優先順位から選ぶ。余った供給を下流へ押し出す配分（プッシュ配分）と、配分比率・目標在庫による分け方はない | [Running Deployment Optimization][sap-13] |
| [E9](https://github.com/iida-masashi/scm-lp-optimizer/issues/44) | PP/DS との連携（段取り状態、能力予約、ブロック計画） | 一部 | 期首の段取り品目（`lines.setup_item`、MILP のみ）、確定数量、入荷予定を取り込める。予約済みの能力は `capacity_overrides` で差し引く。ブロック計画と、能力予約の出力はない | [Lot Size Planning][sap-03]、[Sequence-Dependent Lot-Size Planning][sap-05]、[Prioritization of Customer Demands and Demands with High Volume][sap-10] |

### 5.6 本ツールが補っている点

- **調達ロット**: 最小数量と整数ロットを直接扱えます。SAP のオプティマイザは直接には扱えず、仕入先を拠点として表す回避策が必要です（[Lot Size Planning][sap-03]）。
- 次の機能は、確認した SAP のページには記載がありませんでした（SAP にないことを示すものではありません）: 能力1単位の限界価値の出力、期末在庫の評価、自然言語での質問応答。

## 6. 運用機能の比較（PDF との比較）

| PDF の記載（節） | 判定 | scm-lp-optimizer |
| :--- | :---: | :--- |
| ログとトレースの表示（3.2.4 `rcc_log`） | 対応 | 実行ごとに1行の JSON を、標準エラー出力か `SCM_LP_LOG_FILE` のファイルに書く |
| トレースの詳細度の変更（3.2.4 `/SAPAPO/OPT10`） | 対応 | 環境変数 `SCM_LP_LOG`（`off`、`error`、`warn`、`info`、`debug`） |
| 実行ごとの性能記録（3.2.4 `PERFMON`、DSR の実行時間とメモリ） | 対応 | `run_stats` に、段階別の時間、モデルの大きさ、ソルバーの状態、メモリの最大値を出す。ログにも残る |
| 実行中のプロセスと利用者の一覧（3.2.4 `rcc_session`） | 対応 | `GET /runs` で一覧、`DELETE /runs/{id}` で取り消し。利用者名は記録しない |
| バージョンの表示（3.2.4 `rcc_version`） | 対応 | CLI の `--version` と `GET /health` |
| サーバの稼働確認（4.3.3 `rcc_cust`） | 対応 | `GET /health`。版数と、使えるソルバーの一覧を返す |
| 古いログの削除（4.6.1.4） | 対象外 | サーバに実行データを保存しない |
| バックアップ（4.4） | 対象外 | SAP のオプティマイザと同じく、永続データを持たない |

対応する GitHub Issue: [ログとトレース](https://github.com/iida-masashi/scm-lp-optimizer/issues/45)、[性能記録](https://github.com/iida-masashi/scm-lp-optimizer/issues/46)、[実行の一覧と取り消し](https://github.com/iida-masashi/scm-lp-optimizer/issues/47)、[版数の表示](https://github.com/iida-masashi/scm-lp-optimizer/issues/48)

## 7. 対応の優先順位（提案）

計画の正しさへの影響、使える場面の広さ、変更量から判断しました。

| 順 | 項目 | 理由 | 変更の方向 |
| :---: | :--- | :--- | :--- |
| 1 | C7 段取りの順序 | 業種によっては必須 | 対象業務を決めてから着手する |
| 2 | E3 集約、E4 日次、E5 並列処理 | 規模や計画サイクルが決まらないと効果が分からない | 実データで計算時間を測ってから判断する |
| 3 | C12 コストの自動生成、E8 デプロイメントのプッシュ配分、E9 PP/DS との連携 | 運用のしかたで必要な形が変わる | 計画業務の手順と連携先を決めてから着手する |

## 8. 文書の記載で確認が必要な点

- MILP を時間制限で打ち切っても `status` は `"optimal"` です（README に記載済み）。打ち切りは `run_stats.time_limit_reached`、最適性ギャップは `run_stats.mip_gap` で判別します。

[sap-01]: https://help.sap.com/saphelp_snc70/helpdata/en/09/707b37db6bcd66e10000009b38f889/content.htm
[sap-02]: https://help.sap.com/saphelp_SCM700_ehp01/helpdata/en/7b/3ec95360267614e10000000a174cb4/content.htm
[sap-03]: https://help.sap.com/saphelp_SCM700_ehp01/helpdata/en/b6/40c95360267614e10000000a174cb4/content.htm
[sap-04]: https://help.sap.com/saphelp_snc70/helpdata/en/7f/b9b13bb3ac5b29e10000000a11402f/content.htm
[sap-05]: https://help.sap.com/saphelp_ewm70/helpdata/en/47/fca2fd9fc4384be10000000a42189b/content.htm
[sap-06]: https://help.sap.com/saphelp_SCM700_ehp01/helpdata/en/88/3fc95360267614e10000000a174cb4/content.htm
[sap-07]: https://help.sap.com/saphelp_ewm70/helpdata/en/e1/3da68a086cc046bdc9537ab2ab5135/content.htm
[sap-08]: https://help.sap.com/saphelp_snc70/helpdata/en/46/84fbdbc79e59d8e10000000a1553f6/content.htm
[sap-09]: https://help.sap.com/saphelp_snc70/helpdata/en/3b/726b3c7a64e76ce10000000a11402f/content.htm
[sap-10]: https://help.sap.com/saphelp_ewm70/helpdata/en/46/69715e57557183e10000000a114a6b/content.htm
[sap-11]: https://help.sap.com/saphelp_snc70/helpdata/en/c0/717b37db6bcd66e10000009b38f889/content.htm
[sap-13]: https://help.sap.com/saphelp_snc70/helpdata/en/9c/1f7217305a11d3b6270000e82de178/content.htm
[sap-14]: https://help.sap.com/doc/saphelp_scm700_ehp02/7.0.2/en-US/19/3fc95360267614e10000000a174cb4/content.htm
[sap-15]: https://help.sap.com/saphelp_snc70/helpdata/en/d6/f6d9414b619c39e10000000a155106/content.htm
[sap-16]: https://help.sap.com/saphelp_snc70/helpdata/en/78/4d2a28608611d3b6380000e82de178/content.htm
[sap-17]: https://help.sap.com/saphelp_ewm70/helpdata/en/87/383e4229f1f83ae10000000a1550b0/content.htm
[sap-18]: https://help.sap.com/saphelp_SCM700_ehp01/helpdata/en/47/fe0fb12498662fe10000000a42189b/content.htm
[sap-19]: https://help.sap.com/saphelp_ewm70/helpdata/en/2c/c557e9e330cc46b8e440fb3999ca51/content.htm
[sap-21]: https://help.sap.com/doc/saphelp_scm700_ehp02/7.0.2/en-US/b8/3ec95360267614e10000000a174cb4/content.htm
[sap-23]: https://help.sap.com/saphelp_snc70/helpdata/en/78/4d2a2b608611d3b6380000e82de178/content.htm
