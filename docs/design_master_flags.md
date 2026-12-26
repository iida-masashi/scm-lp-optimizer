# 設計: マスタのフラグで処理を切り替える

状態: 実装済み。使い方は[データ辞書 3.23](data_dictionary.md#323-行ごとの処理の選択)。

`config` で全体に1つしか選べない処理を、拠点×品目などのマスタの行ごとに選べるようにする設計です。考え方は openSCM の Issue 335（計画の方式をマスタのフラグで切り替える）に合わせます。

## 1. 共通の決まり

1. **空欄は「全体設定に従う」**。全体設定が無い処理では、今の動きになる。
2. **値を入れない限り、計画は変わらない**。
3. 値は文字列の選択肢にする（`true` / `false` にしない）。後から選択肢を増やせるようにするため。
4. 選択肢にない値は入力エラーにする。効かない組み合わせもエラーにする（例: 期限の無い品目に `expired_stock` を入れる）。
5. 画面（`src/ui/data.js`）では選択肢から選ぶ。
6. `legacy_openscm_parity: true` では、フラグを入れると入力エラーにする。
7. 優先順位は「行のフラグ → `config` → 既定」の順とする。

## 2. 追加するフラグ

### 2.1 全体設定を、行ごとに上書きするもの

| フラグ | 置き場所 | 選択肢 | 空欄のとき | 使う場面 | 優先 |
| :--- | :--- | :--- | :--- | :--- | :--- |
| `sourcing_mode` | `item_locations`（納品先の行） | `fixed`: リードタイムが最短の経路だけを使う / `dynamic`: 費用で経路を選ぶ | `config.dynamic_sourcing` | 供給元が契約で決まった品目と、自由に選べる品目が混在する | 高 |
| `expired_stock` | `item_locations` | `dispose`: 廃棄する / `continue`: ペナルティを払って使い続ける | `config.expired_stock` | 食品は廃棄し、部品は使い続ける | 高 |
| `lot_sizing` | `item_locations`、`transport_routes` | `enforce`: ロットと最小・最大数量を守る / `ignore`: 1個単位で計画する | `config.constraints.lot_sizes` | ロットを守る必要の強さが品目で違う | 中 |
| `safety_stock_basis` | `item_locations` | `quantity`: 不足数に比例 / `ratio`: 不足の割合が大きいほど重い | `config.safety_stock_basis` | 不足を拠点間で均等にしたい品目だけに使う | 中 |
| `holding_cost_basis` | `locations` | `ending`: 期末在庫 / `average`: 平均在庫 | `config.holding_cost_basis` | 外部倉庫と自社倉庫で、保管料の計算方法が違う | 低 |

- `sourcing_mode` は、配分比率（`quota_pct`、`sourcing_quotas`）のある納品先では今と同じく比率を優先する。
- `lot_sizing` を `transport_routes` に置くのは、輸送ロットが経路ごとのため。経路の行が空欄なら、納品先の行ではなく `config` に従う。

### 2.2 全体設定が無く、今は固定のもの

| フラグ | 置き場所 | 選択肢 | 空欄のとき | 使う場面 | 優先 |
| :--- | :--- | :--- | :--- | :--- | :--- |
| `usage` | `line_eligibility` | `auto`: 計画で自由に使う / `manual`: 計画では使わない | `auto` | 緊急時だけ使う代替ラインを登録しておく | 高 |
| `usage` | `transport_routes` | `auto` / `manual`（同上） | `auto` | 緊急輸送や、顧客の承認が必要な供給元を登録しておく | 高 |
| `demand_policy` | `item_locations` | `lost`: 欠品は失注 / `backorder`: 翌週以降に納める | `backorder_skus` にある品目は `backorder`、ほかは `lost` | 同じ品目でも、拠点や顧客で扱いが違う | 中 |
| `prebuild_max_weeks` | `item_locations` | 週数（0 は前倒ししない） | 制限なし | 保管費の高い品目や期限の短い品目を、早く作りすぎない | 中 |

- `usage: manual` の行を使えば欠品が減る場合は、警告 `manual_source_could_help` で知らせる。判定は、欠品した品目と、使っている経路と BOM をさかのぼった供給元の品目に、`manual` の行があるかどうかで行い、計画の計算はやり直さない。
- `prebuild_max_weeks` は「週末の在庫 ≦ 先の `n` 週の需要＋安全在庫」という上限にする。
  - 上限の超過には欠品より高いペナルティを付け、能力が足りない場合も早く作りすぎないようにする。
  - ロットや最小数量で超える分は、ロット1回分まで上限に加えて認める。ペナルティ付きで認める方法では、ペナルティが欠品より安いと能力不足のときに上限が守られず、高いとロットを作らずに欠品を選ぶため。
  - 期首在庫と確定した入荷は、残っている間はその量まで認める。ペナルティを付けると、在庫を減らすためだけに不要な生産や出荷をする計画になるため。

### 2.3 対象にしないもの

| 処理 | 理由 |
| :--- | :--- |
| `solver`、`time_decomposition`、`highs_threads` などの計算の設定 | 問題全体を1回で解くので、品目ごとに変えられない |
| `demand_priority`、`profit_maximization`、`cost_weights` | 計画全体の目的を決めるもので、品目ごとに変えると費用を比べられない |
| `deployment_rule`、`plan_mode` | 計画の種類を決めるもの。まず全体設定のままとし、要望があれば検討する |
| すでに行ごとに選べるもの: `can_procure`、`safety_stock_weeks` と `safety_stock_qty`、`shortage_penalty`、`max_delay_weeks`、`setup_carryover` | 今の形で足りる |
| ロットサイズの手順（固定ロット、週数分まとめる、最大在庫まで補充） | 最適化では、最小数量・倍数・段取り費・在庫費からまとめ方を決める。手順を固定すると、費用の最小化と競合する |
| 予測と受注の消費 | 入力の需要は消費した後の値を前提にしている。openSCM 側で行う |

## 3. 実装の方針

行の値と `config` のどちらを使うかの判断が散らばらないよう、モデルを作る最初に1回だけ決めます（`lp_model/options.rs`）。

```rust
/// 行のフラグと config から決めた、拠点×品目ごとの処理。
pub struct ItemOptions {
    pub dynamic_sourcing: bool,
    pub expired_stock: ExpiredStock,
    pub lots: bool,
    pub safety_stock_basis: SafetyStockBasis,
    pub holding_cost_basis: HoldingCostBasis,
    pub backorder: bool,
}
// LpModel に options: Vec<ItemOptions> を持ち、model.options[p] で引く。
```

| フラグ | 主に変える箇所 |
| :--- | :--- |
| `sourcing_mode` | `lp_model/builder.rs`（経路の選択）、`lp_model/cost.rs`（安い経路の警告） |
| `expired_stock` | `lp_model/shelf_life.rs`、`analytics/mod.rs` |
| `lot_sizing` | `lookups.rs` の `drop_disabled_constraints`、`lp_model/limits/`（最大数量）、`lp_model/sourcing.rs` |
| `safety_stock_basis` | `lp_model/soft.rs`、`analytics/costs.rs` |
| `holding_cost_basis` | `lp_model/objective.rs`、`analytics/costs.rs` |
| `usage` | `lookups.rs`（`manual` の行を計画用の一覧に入れない）。代替ラインへの振替は `postprocess/capacity_clip.rs` も同じ一覧を使うので、一緒に止まる |
| `demand_policy` | `lp_model/builder.rs` の `backorder_pairs`、`lp_model/demand.rs` の入力検査 |
| `prebuild_max_weeks` | `lp_model/soft.rs`（在庫の上限と同じ形の行を加える） |

`transport_routes` の `manual` の経路に確定数量や輸送中の入荷がある場合は、その数量を必ず計画に残します。ほかに使える経路があれば、確定分はその経路で運びます。経路がすべて `manual` の納品先では、経路を残したまま、確定した週以外の入荷を 0 に固定します。

## 4. テスト

フラグごとに、次の4つを確かめます。

1. 空欄なら、計画も応答も変更前と完全に同じになる。
2. すべての行に同じ値を入れると、`config` で同じ値を選んだときと同じ計画になる。
3. 2つの品目に違う値を入れると、それぞれの動きになる。
4. 選択肢にない値、効かない組み合わせ、`legacy_openscm_parity` との併用がエラーになる。

2 は、全体設定のあるフラグ（2.1）だけが対象です。

## 5. `prebuild_max_weeks` の影響

週に30個まで調達でき、需要が 10、10、10、10、100 個の品目で確かめた結果です。

| 上限 | 欠品 |
| :--- | :---: |
| なし | 0 |
| 1 週 | 40 |
| 0 週 | 70 |

ほかのテスト用データ42件の全品目に指定した場合、求解時間の合計は 171 ms から 175〜183 ms になりました。1週以上では欠品も費用もほとんど変わらず、0週では欠品の合計が約2%増えました。

## 6. 決定した項目

| 項目 | 決定 |
| :--- | :--- |
| `usage: manual` の行を使えば欠品が減るとき | 警告だけ出す |
| `sourcing_mode: dynamic` と配分比率の両方があるとき | 配分比率を優先する |
| フラグの名前 | この設計の名前 |
