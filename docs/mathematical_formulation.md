# 数理最適化モデル・アルゴリズム解説 (Mathematical Formulation)

本ドキュメントでは、`scm-lp-optimizer` が内部で構築・求解する**マルチ期間・能力制約付き線形計画（Multi-Period Capacitated LP）** の数理定式化およびポスト処理パイプラインを解説します。

---

## 1. インデックスと集合 (Sets & Indices)

- $p \in \{0, \dots, N-1\}$: 計画対象となる **拠点×品目ペア** `(location, sku)` の集合（辞書順ソート）。
  - 各ノード $p$ はマスタ定義に基づき、以下の3つの供給能力フラグを持ちます：
    - `can_produce` ($\text{canProduce}_p \in \{\text{true}, \text{false}\}$): 当該拠点に製造能力 (`max_capacity`) があり、かつ親品目として BOM が定義されている場合 `true`
    - `can_replenish` ($\text{canReplenish}_p \in \{\text{true}, \text{false}\}$): 当該拠点・品目を着地 (`to_location`, `sku`) とする輸送ルートが存在する場合 `true`
    - `can_procure` ($\text{canProcure}_p \in \{\text{true}, \text{false}\}$): 外部サプライヤーからの購買調達が可能である場合 `true`（`item_locations.can_procure` で明示指定可能。未指定時は「製造も拠点間補充もされず、どの拠点でも製造品目として登録されていない原材料SKU」が自動的に `true` となります）
- $t \in \{0, \dots, T-1\}$: 週次計画バケット（`week_start` の昇順ソート）。
  - **一様週次軸の検証**: 隣接する `week_start` の間隔がすべて **7日間** であることを求解前に検証します（欠落週や月次混在がある場合はリードタイムのシフトが歪むためエラーを返します）。
- $e \in \mathcal{E}_{\text{tr}}$: 拠点間輸送エッジ $(p_{\text{src}}, p_{\text{dst}}, LT_e, \text{cost}_e)$ の集合。

---

## 2. 事前計算：下流需要伝播と安全在庫ターゲット

### 2.1 下流需要のトポロジカル逆伝播 (`propagate_downstream_demand`)
各ノード $p$ の外生需要（顧客販売需要 `sales_qty`） $D_{p, t} = \max(0, \text{sales}_{p, t})$ に加え、安全在庫ターゲット計算用の実効需要 $\tilde{D}_{p, t}$ を、下流（消費側）から上流（供給側）へトポロジカル順序で逆伝播して算出します：

- **輸送ルート $(p_{\text{src}} \to p_{\text{dst}}, LT_{\text{tr}}, q)$**:
  $$\tilde{D}_{p_{\text{src}}, t} \mathrel{+}= q \cdot \tilde{D}_{p_{\text{dst}}, t + LT_{\text{tr}}}$$
- **BOM $(p_{\text{child}} \to p_{\text{parent}}, \text{qty}_{\text{eff}}, LT_{\text{prod}})$**:
  $$\tilde{D}_{p_{\text{child}}, t} \mathrel{+}= \text{qty}_{\text{eff}} \cdot \tilde{D}_{p_{\text{parent}}, t + LT_{\text{prod}}}$$
  ここで、スクラップ率 $s \in [0, 1)$ を考慮した実効部品所要量は $\text{qty}_{\text{eff}} = \frac{\text{quantity}}{1 - s}$ です。

### 2.2 動的安全性在庫ターゲット (`compute_safety_stock_target`)
各ノード $p$ の安全在庫週数 $W_{p}^{\text{ss}}$（`safety_stock_weeks`）に対し、週 $t$ 末の目標安全在庫量 $SS^{\text{target}}_{p, t}$ は、翌週以降の先行 $W_{p}^{\text{ss}}$ 週分の実効需要の合計として算出されます：

$$SS^{\text{target}}_{p, t} = \sum_{j=1}^{\lfloor W_p^{\text{ss}} \rfloor} \tilde{D}_{p, t+j} + \left(W_p^{\text{ss}} - \lfloor W_p^{\text{ss}} \rfloor\right) \tilde{D}_{p, t + \lfloor W_p^{\text{ss}} \rfloor + 1}$$

※計画ホライズン末尾（$t + j \ge T$）を超える期間については、直近 $K$ 週（デフォルト $K=4$ 週、`terminal_lookback_weeks` で変更可）の平均実効需要を外挿してターゲット維持を図ります。

`safety_stock_qty` があるときは、週ごとにこの数量と上の値の大きいほうを目標にします。`max_inventory_qty` があるときは、目標をその値までに抑えます。

---

## 3. 決定変数 (Decision Variables)

すべての決定変数は連続非負変数（$\ge 0$）です。

### 3.1 基本変数（各ペア $p$・各週 $t$ ごとに 6 スロット）
1. $P_{p, t}$ (`SLOT_P`): 週 $t$ に完成・入庫する**計画生産量**（製造リードタイム $LT^{\text{prod}}_p$ 週前に着手し、週 $t$ に利用可能となる量）
2. $R_{p, t}$ (`SLOT_R`): 週 $t$ に着荷・入庫する**計画拠点間補充量**（輸送リードタイム $LT^{\text{tr}}$ 週前に出荷元から発送され、週 $t$ に着地へ届く量）
3. $I_{p, t}$ (`SLOT_I`): 週 $t$ 末の**計画期末在庫量**
4. $U_{p, t}$ (`SLOT_U`): 週 $t$ の**未充足需要量（品切れ / バックオーダー量）**
5. $E_{p, t}$ (`SLOT_E`): 週 $t$ に外部サプライヤーへ発注する**計画購買発注量（Order Release）**（購買リードタイム $LT^{\text{proc}}_p$ 週後の週 $t + LT^{\text{proc}}_p$ に着荷）
6. $SS_{p, t}$ (`SLOT_SS`): 週 $t$ 末の**安全在庫目標未達スラック量（Safety Stock Violation）**

### 3.2 拡張変数
7. $TR_{e, t}$: **ネットワーク設計用・輸送エッジ別流量変数**
   - `formulation_mode = "scipy"` の場合、クォータ比率固定（`quota_pct`）でない着地について、各輸送ルート $e = (p_{\text{src}} \to p_{\text{dst}})$ ごとに週 $t$（着地到着週基準）の輸送量 $TR_{e, t} \ge 0$ を導入します。`dynamic_sourcing: false`（既定）では、着地ごとに選んだ1経路だけが対象です。クォータの着地は $R$ に比率を掛けて引き当て、$TR$ は使いません。クォータだけのモデルと、クォータを含む `legacy_openscm_parity` では、$TR$ を作りません。
8. $D^P_{p, t}, D^R_{p, t}$: **計画安定化（Plan Stability）L1偏差変数**
   - `plan_stability_lambda` ($\lambda > 0$) が設定されている場合、前回計画値（入力 `facts` の `production_qty`, `replenishment_qty`）からの絶対変動量 $|P_{p, t} - P^{\text{prev}}_{p, t}|$, $|R_{p, t} - R^{\text{prev}}_{p, t}|$ を表す補助変数です。
9. $O, M, G, X, Y$: 能力の拡張、最低稼働の未達、保管能力の超過、最大在庫の超過、安全在庫の割合評価の変数。指定があるときだけ加えます（5.3.2）。
10. 需要区分、荷役、輸送手段、配分、数量別の単価の変数。指定があるときだけ加えます（5.3.3〜5.3.6）。
11. 有効期限、後継品、固定した計画の不足の変数。指定があるときだけ加えます（5.3.8〜5.3.10）。
12. $X_{r,t}$: 追加の製法 $r$ で作る量。`recipes` があるときだけ加えます（5.3.11）。

---

## 4. 目的関数 (Objective Function)

次の線形目的関数 $\min c^T x$ を最小化します。利益最大化も同じ形で、係数だけが変わります（4.1）：

$$\min \sum_{p=0}^{N-1} \sum_{t=0}^{T-1} \left( c^P_{p, t} P_{p, t} + c^R_{p, t} R_{p, t} + c^E_{p, t} E_{p, t} + c^I_{p, t} I_{p, t} + c^U_{p, t} U_{p, t} + c^{SS}_{p, t} SS_{p, t} \right) + \sum_{e \in \mathcal{E}_{\text{tr}}} \sum_{t=0}^{T-1} c^{\text{tr}}_e TR_{e, t} + \lambda \sum_{p, t} \left( D^P_{p, t} + D^R_{p, t} \right)$$

各係数の決定ルールは以下の通りです：
- **在庫保管コスト $c^I_{p, t}$**:
  - 拠点に原価比例保管費率 `holding_cost_rate`（**年率**）があり、品目に原価 `cost` がある場合は $(r^{\text{hold}}_{\text{loc}} / 52) \times \text{cost}_p$（週次換算）。
  - それ以外は拠点の `holding_cost`、未指定時は `config.holding_cost`（デフォルト `1.0`）。
  - `holding_cost_basis = "average"` では、コストを $c^I (I_{p,t-1}+I_{p,t})/2$ とします。係数は最終週だけ $c^I/2$、他の週は $c^I$ です（期首在庫の分は定数なので、目的関数には含めません）。
- **生産コスト $c^P_{p, t}$**: **付加価値**（品目原価 − 子部品原価合計。子部品係数は `quantity/(1−scrap)/yield`、子の原価は `cost` → `procurement_unit_cost`、負値は 0）に `variable_manufacturing_cost` を加算。BOM を持たない品目は `item_locations.cost`、未指定時は `config.production_cost`（デフォルト `5.0`）。
- **外部調達コスト $c^E_{p, t}$**: `item_locations.procurement_unit_cost` ➔ `item_locations.cost` ➔ `config.procurement_cost`（デフォルト `0.1`）の優先順。
- **輸送補充コスト $c^R_{p, t}$ / $c^{\text{tr}}_e$**: ルートの `transport_cost_per_unit`、未指定時は `config.replenishment_cost`（デフォルト `2.0`）。
- **品切れペナルティ $c^U_{p, t}$**:
  - コスト最小化（`profit_maximization = false`、既定）: $\max(\text{price}_p, w_{\text{short}})$（ただし $w_{\text{short}}$ は `config.shortage_penalty`、デフォルト `1000.0`）。`item_locations.shortage_penalty` があれば、その値に置き換えます。
  - 利益最大化モード（`profit_maximization = true`）: 週別の純単価 $\max(0,\ \text{price}_{p,t} - s_p)$。$\text{price}_{p,t}$ は `facts.unit_price`、なければ `item_locations.price`、$s_p$ は `variable_selling_cost`。単価がなければ $w_{\text{short}}$。安全在庫割れペナルティの上限には `item_locations.price` による品目単位の値を使います。
  - **バックオーダー品目 (`backorder_skus`、拠点×品目ごとには `demand_policy`)**: 繰り越し1週間あたり `config.backlog_penalty_per_week`（デフォルト `50.0`）が加算され、さらにホライズン最終週 $t = T-1$ の未解消バックオーダーには `shortage_cost` が課されます。
- **安全在庫割れペナルティ $c^{SS}_{p, t}$**: `config.ss_violation_penalty`（デフォルト `100.0`）。

---

### 4.0 コストの重み (`config.cost_weights`)

種別 $k$ の係数に重み $w_k \ge 0$（既定 1.0）を掛けます。$c^{SS}$ などの派生する係数は、重みを掛ける前の単価から求めてから、その種別の重みを掛けます。終端在庫の評価単価だけは、重み付きの単価で計算した供給単位コスト $v^w_p$ を使い、$\min(\text{評価単価},\ 0.99\,v^w_p)$ とします。

`cost_summary` は、重みを掛ける前の係数で各項を種別ごとに集計したものです。重みがすべて 1.0 のとき、`solver_solution.total` は目的関数値と一致します（丸めと、平均在庫基準での期首在庫の定数、確定セルを緩めたときの報酬を除く）。

### 4.1 利益最大化モードの追加ルール

- **変動原価**: `variable_cost` があれば、上記の原価 `cost` をすべてこの値に置き換えます。
- **終端在庫**: `terminal_inventory_value` $\tau_p$ があれば、最終週の在庫係数は $c^I - \min(\tau_p,\ 0.99\,v_p)$（$v_p>0$ のとき）。
- **引当優先度**: `allocation_priority` による欠品コストの割増は適用しません。
- **安全在庫割れペナルティの上限**: $c^{SS}_p \leftarrow \min\bigl(c^{SS}_p,\ 0.5\,m_{\min}/T\bigr)$。$m_{\min}$ は単価のある需要の $\text{純単価}_{p,t}-v_p$ の正の最小値（該当がなければ上限なし）。
- **能力クリップの優先順位**: 利益マージンは `price − variable_selling_cost − cost`。
- コスト最小化モードでは、利益最大化専用の項目はすべて無視します。

---

## 5. 制約条件 (Constraints)

### 5.1 在庫バランス等式制約 ($A_{\text{eq}} x = b_{\text{eq}}$)
各ノード $p$・各週 $t$ について、以下の物質保存則（Material Balance）が成立します：

$$I_{p, t} - I_{p, t-1} - P_{p, t} - R_{p, t} - E_{p, t - LT^{\text{proc}}_p} - U^{\text{net}}_{p, t} + \text{BOM消費}_{p, t} + \text{輸送出荷}_{p, t} = \text{SR}_{p, t} - D_{p, t} + \delta_{t=0} I^{\text{init}}_p$$

- **初期在庫 $I^{\text{init}}_p$**: $t=0$ において右辺に加算されます（$t=0$ では $I_{p, -1} = 0$）。
- **確定入荷予定 $\text{SR}_{p, t}$**: `scheduled_receipts` を週バケットに集計した確定入荷量です。
- **未充足需要項 $U^{\text{net}}_{p, t}$**:
  - 通常（Lost Sales）品目: $U^{\text{net}}_{p, t} = U_{p, t}$
  - バックオーダー（Backorder）品目: $U^{\text{net}}_{p, t} = U_{p, t} - U_{p, t-1}$（前期の未充足需要が当期の要求として繰り越されます）
- **BOM消費 $\text{BOM消費}_{p, t}$**:
  - 子部品 $p$ を消費する親品目 $p_{\text{parent}}$（製造リードタイム $LT^{\text{prod}}$、実効所要量 $q_{\text{eff}}$）に対し、親が週 $t + LT^{\text{prod}}$ に完成させる生産量 $P_{p_{\text{parent}}, t + LT^{\text{prod}}}$ のために週 $t$ に引き落とされます。
  - ※ $t=0$ においては、リードタイム内の初期期間 $t' \in \{0, \dots, LT^{\text{prod}}\}$ の生産分がまとめて $t=0$ の在庫から引き落とされます。
- **輸送出荷 $\text{輸送出荷}_{p, t}$**:
  - 供給元 $p$ から着地 $p_{\text{dst}}$（輸送リードタイム $LT^{\text{tr}}$）への発送量は、着地に週 $t + LT^{\text{tr}}$ に到着する補充量 $R_{p_{\text{dst}}, t + LT^{\text{tr}}}$（またはエッジ変数 $TR_{e, t + LT^{\text{tr}}}$）として週 $t$ に引き落とされます。

### 5.2 製造ライン能力制約 ($A_{\text{ub}} x \le b_{\text{ub}}$)
拠点・製造ライン `(loc, line)` に紐づく品目集合 $P_{\text{line}}$ について、週 $t$ の生産量はライン能力上限を超えません：

- **時間ベース能力制約**（ラインの稼働可能時間 `available_hours_per_week` $> 0$ かつ全割当品目に生産レート `rate_per_hour` ($r_p$) および歩留まり `yield_rate` ($\eta_p$) が定義されている場合）:
  $$\sum_{p \in P_{\text{line}}} \frac{1}{r_p \times \eta_p} P_{p, t} \le \text{Hours}_{\text{loc}, \text{line}, t}$$
- **数量ベース能力制約**（上記以外の場合）:
  $$\sum_{p \in P_{\text{line}}} P_{p, t} \le \text{Cap}_{\text{loc}, \text{line}, t}$$

### 5.3 拠点全体能力制約・保管倉庫能力制約
- 特定ラインに紐づかない製造品目については、拠点能力 $\text{LocCap}_{\text{loc}, t}$ を上限とします。
- `locations.max_storage_capacity` が設定されている拠点では、当該拠点の全品目の期末在庫合計が保管能力を超えません：
  $$\sum_{p \in P_{\text{loc}}} I_{p, t} \le \text{StorageCap}_{\text{loc}}$$

5.2 と 5.3 の制約は、`config.constraints` の `production_capacity` / `storage_capacity` で外せます。

### 5.3.1 週別の上限（`quantity_limits` / `transport_capacities` / 最大ロット / `calendar_closures`）
- **1つの数量への上限**は、変数の上界にします。生産は $P_{p,t}$、発注は $E_{p,t}$（発注週）、期末在庫は $I_{p,t}$、経路 $e$ の輸送は出荷週 $t$ に対する $f_{e,\,t+LT^{\text{tr}}_e}$ です。最大ロットは毎週の上限、休業週は上限 0 として扱います。同じ数量に複数の上限があれば、最も小さい値を使います。
- 経路 $e$ の輸送量 $f_{e,t}$ は、動的調達では $TR_{e,t}$、それ以外では $\text{mult}_e\,R_{p_{\text{dst}},t}$ です。
- **輸送能力**（単位換算 $a_e = 1/\text{factor}$）: $\displaystyle\sum_{e \in \text{区間}} a_e\, f_{e,\,t+LT^{\text{tr}}_e} \le \text{Cap}_t$
- **総入庫**: $P_{p,t} + R_{p,t} + E_{p,\,t-LT^{\text{proc}}_p} + SR_{p,t} \le \text{Max}_{p,t}$。下限は $\ge \text{Min}_{p,t} - S_{p,t}$（$S \ge 0$、単価は $c^{SS}_p$）。
- **在庫の下限**: $SS^{\text{target}}_{p,t}$ をこの値まで引き上げます。
- 1つの数量への上限は、ロットの倍数に切り下げてから使います（丸めの後に作れる最大量と LP の上限を一致させるため）。
- 確定数量が上限を超えるセルでは、上限を確定数量まで引き上げ、警告 `firm_exceeds_limit` を返します。
- 在庫の上限が原因で実行不能になったときは、在庫の超過量の合計を最小にする問題を解き、守れないセルを入力エラーで示します。

### 5.3.2 費用を払って超えられる制約（`lp_model/soft.rs`）
指定のある制約にだけ、超過・未達の量を表す変数（0 以上）を加えます。
- **能力の拡張** $O_{\text{line},t} \le \text{max\_overtime}$: ライン能力の行の左辺に $-O$ を加えます。拠点能力の行にも、数量に換算して加えます。費用は $\text{overtime\_cost}\cdot O$ です。
- **最低稼働** $M_{\text{line},t}$: $\text{使用量}_{\text{line},t} + M_{\text{line},t} \ge \min(\text{min\_usage},\ \text{通常能力}_t)$。使用量は代替ラインとしての生産を含みます。
- **保管能力の超過** $G_{l,t} \le \text{max\_storage\_overflow}$: 保管能力の行の左辺に $-G$ を加えます。
- **最大在庫** $X_{p,t}$: $I_{p,t} - X_{p,t} \le \text{max\_inventory\_qty}_p$。
- **前倒しの上限**（`prebuild_max_weeks` = $n$）: $I_{p,t} - X^{\text{pre}}_{p,t} \le \max\left(\sum_{r=t+1}^{t+n} d^{\text{need}}_{p,r} + SS^{\text{target}}_{p,t} + q_{p,t},\ L_{p,t}\right)$。$d^{\text{need}}$ は供給先と親品目の分を含む需要、$q$ はロット1回分の余裕、$L_{p,t}$ は期首在庫と確定した入荷から自拠点の販売を引いた残りです。$X^{\text{pre}}$ の単価は欠品の単価の最大値の 10 倍なので、ほかに方法がないときだけ超えます。$L$ から供給先と親品目の分を引かないのは、その分を引くと、上限を守るためだけに不要な生産や出荷をする計画になるためです。
- **安全在庫の割合評価**（`safety_stock_basis = "ratio"`）: $SS_{p,t} - Y_{p,t,k} \le 0.2\,k\,SS^{\text{target}}_{p,t}$（$k=1,\dots,4$）。$Y$ の単価は $0.2\,c^{SS}_p$ です。不足が目標の 20% 増えるごとに、1個あたりのペナルティが基本の 1.0 倍から 1.8 倍まで上がります。不足をそのまま目標で割って評価すると、目標の大きい品目ほど1個あたりが安くなり、不足がその品目に集まります。

整数計画では、LP が拡張を使った週だけ、最大拡張量までの切り上げを認めます。最大在庫と保管能力には丸めの後の調整がなく、ロットの切り上げで超えた量は応答に出します。

### 5.3.3 需要区分と最大遅延（`lp_model/demand.rs`）
- 品目 $p$ の需要を区間 $k$（区分と数量の範囲）に分け、区間ごとの欠品 $u_{p,k,t} \ge 0$ を加えます。$\sum_k u_{p,k,t} = U_{p,t}$、繰り越さない品目では $u_{p,k,t} \le d_{p,k,t}$ です。
- 倍率 $f_k$ の区間の欠品と繰り越しの単価は、品目の単価の $f_k$ 倍です。
- 最大遅延 $m$ 週の品目では、期限を過ぎた需要を納入をあきらめた量に移し、欠品の単価を掛けます。
- **厳密な優先順位**（`demand_priority = "strict"`）: 優先順位の順に、その段階の欠品の費用を最小にし、最小値（相対の許容誤差は `lp` が $10^{-6}$、`highs` と `milp` が $10^{-9}$）を上限として固定して次に進みます。`highs` は前の段階の解から続けて解き、`milp` は前の段階の解を初期解にします。最後に本来の目的関数を最小にします。MILP の制限時間は各段階で等分します。

### 5.3.4 荷役と輸送手段（`lp_model/logistics.rs`）
- **荷役能力**: 拠点 $l$ の週 $t$ の入庫（輸送・調達の入荷、入荷予定）と出庫（他拠点への出荷、需要への納入）の合計を、単位換算して $\text{Cap}_{l,t}$ 以下にします。荷役の単価は、対応する数量の費用になります。
- **輸送手段**: 区間の出荷週ごとに、車種 $v$ の台数 $n_{v,t} \ge 0$ を加えます。$\sum_e a_e f_{e,t} \le \sum_v \text{cap}_v\, n_{v,t}$、$n_{v,t} \le \text{max}_v$、費用は $\text{fixed}_v\, n_{v,t}$ です。$n$ は MILP では整数、LP では連続です。最終計画では、出荷量を運べる最も安い整数の組み合わせで計算します。

### 5.3.5 供給元の配分（`lp_model/sourcing.rs`）
有効期間の先頭から週 $t$ までの供給元 $s$ の累計を $Q_{s,t}$、目標の割合を $\sigma_s$ とします。
$$Q_{s,t} - \sigma_s \sum_{s'} Q_{s',t} = O^+_{s,t} - O^-_{s,t}, \qquad O^\pm \ge 0$$
$O^+$ と $O^-$ に `over_penalty` と `under_penalty` を掛けます。既定は $\min(\text{ss\_violation\_penalty},\ 0.5\,c^U_p)$ です。累計で比べるので、経路が交互にロットを出しても、割合が合えばペナルティは付きません。

### 5.3.6 数量別の単価（`lp_model/tiers.rs`）
閾値 $A_j$ で単価が $\Delta_j$ 変わるとき、超えた量 $W_{j,t}$ に $\Delta_j$ を掛けます。
- 上がる単価（$\Delta_j>0$）: $W_{j,t} \ge q_t - A_j$、$W_{j,t}\ge 0$。連続変数だけで正しい費用になります。
- 下がる単価（$\Delta_j<0$、MILP のみ）: 二値変数で、数量が $A_j$ を超えたときだけ $W_{j,t}>0$ を認めます。

### 5.3.7 変動幅の上限（`plan_change_limits`）
前回の計画値 $q^{\text{prev}}$ と幅 $\delta$ から、$q^{\text{prev}}-\delta \le q \le q^{\text{prev}}+\delta$ とします。上側は必ず守ります。下側は、能力や材料が足りないときに、欠品より高い単価を払って下回れます。

### 5.3.8 有効期限（`lp_model/shelf_life.rs`）
使える週数を $L$（`shelf_life_weeks` − `min_remaining_shelf_life_weeks`）、週 $t$ の入荷と生産の合計を $A_{p,t}$、週 $t$ 末にまだ使える期首在庫を $B_{p,t}$ とします。古い在庫から先に使うので、使える在庫は最近の入荷だけで決まります。
$$I_{p,t} \le X^{\text{old}}_{p,t} + \sum_{r=t-L+2}^{t} A_{p,r} + B_{p,t}$$
- `expired_stock = "dispose"`: $X^{\text{old}}=0$ とし、超える分を廃棄します。廃棄量 $W_{p,t}$ を在庫収支から引いてペナルティを掛けます。$W$ の累計は、期限に達した入荷の累計までに限ります。使える在庫を、保管費を減らすために捨てる計画を防ぐためです。
- `expired_stock = "continue"`: $X^{\text{old}}$ を期限切れのまま持つ量とし、1個・1週ごとにペナルティを掛けます。

ペナルティの単価は `expired_stock_penalty`、既定は供給単位コストです（利益最大化では安全在庫ペナルティの上限で頭打ち）。最終計画でも、丸めた後の数量から同じ式で期限切れの量を計算し直します。

### 5.3.9 後継品（`lp_model/substitution.rs`）
旧品 $a$ から後継品 $b$ への代替量 $S_{a,b,t} \ge 0$ を、$a$ の在庫収支に $+S$、$b$ の在庫収支に $-\rho S$ として加えます（$\rho$ は `ratio`）。$S$ は、その週の $a$ の需要と部品としての使用量の合計までです。
- 切り替え後の週では、$a$ の新しい生産と調達を 0 に固定します。
- 残在庫がある間は旧品を使い、代替は後の週に寄せます。
- 需要の伝播では、切り替え後の旧品の需要を後継品に移します。

### 5.3.10 固定する計画とデプロイメント（`lp_model/freeze.rs`）
- `planning_scope` の範囲の外、およびデプロイメントの生産と調達は、$P$・$R$・$E$ を `facts` の値に固定します。能力や上限を超える固定数量は、制約の右辺をその量まで広げて認めます。
- 固定した計画に必要な引当 $N_{p,t}$ を賄えない量 $V_{p,t}\ (0 \le V \le N)$ を在庫収支に加えます。単価は、`fixed_demand = "demand"` では品目の欠品ペナルティ、`"hard"` では最大の欠品ペナルティの 100 倍です。
- `external_stock = "ignore"` では、範囲の外の供給元に、費用のない供給を加えます。
- `deployment_rule` が `"proportional"` か `"priority"` のときは、需要区分の厳密な優先順位（5.3.3）と同じように段階的に解きます。欠品の合計と早い週の欠品を先に最小にし、次に配分の目標、最後に本来の目的関数を最小にします。

### 5.3.11 追加の製法（`lp_model/recipes.rs`）

$P_{p,t}$ は品目の合計のまま、追加の製法 $r$（`recipes`）で作る量 $X_{r,t}\ge 0$ をその内数として持ちます。代替ラインの量を $A_{e,t}$ とします。

$$
\begin{aligned}
&\textstyle\sum_r X_{r,t}+\sum_e A_{e,t}\le P_{p,t}\\
&\text{部材 }c\text{ の消費}=q_{c}P_{p,t}+\textstyle\sum_r (q_{c,r}-q_{c})X_{r,t}\\
&\text{標準のラインの負荷}=h\,(P_{p,t}-\textstyle\sum_r X_{r,t}-\sum_e A_{e,t}),\qquad \text{製法 }r\text{ のラインの負荷}=h_r X_{r,t}\\
&\text{目的関数に加える費用}=\textstyle\sum_r (v_r-v)X_{r,t}
\end{aligned}
$$

$q$ は歩留まりとスクラップを含む1個あたりの部材の量、$h$ は1個あたりの時間、$v$ は加工費です。添字 $r$ のないものは標準の製法の値です。$v_r<v$ なら費用の差は負になります。

- 標準の製法が使えない週は $P_{p,t}=\sum_r X_{r,t}$、製法 $r$ が使えない週は $X_{r,t}=0$、どの製法も使えない週は $P_{p,t}=0$ とします。
- 製法の `max_production_qty` は $X_{r,t}$ の上限です。確定した週は $X_{r,t}$ を `firm_recipe_production` の数量に固定します。
- 供給単位コスト $v_p$（8章）は、全製法のうち最も安いものを使います。
- `milp` では、標準の製法の量 $S_{p,t}=P_{p,t}-\sum_r X_{r,t}$ の列を加え、8.3 の $Z$ と $Y$ を $P$ の代わりに $S$ と各 $X$ に付けます。
- 後処理では製法ごとの量をロットに丸めてから合計し、能力の超過や部材の不足による削減も製法ごとに行います。過剰在庫を減らすときは、加工費の高い製法から減らします。

### 5.4 安全在庫フロア制約
$$I_{p, t} + SS_{p, t} \ge SS^{\text{target}}_{p, t} \quad \Longleftrightarrow \quad -I_{p, t} - SS_{p, t} \le -SS^{\text{target}}_{p, t}$$

### 5.5 フリーズフェンス（固定期間）と境界条件
- `production_fence_weeks` ($F^P$) 内の週 $t < F^P$ では、$P_{p, t} = P^{\text{prev}}_{p, t}$ に固定されます。
- `replenishment_fence_weeks` ($F^R$) 内の週 $t < F^R$ では、$R_{p, t} = R^{\text{prev}}_{p, t}$ に固定されます。
- リードタイム未満の初期週（$t < LT^{\text{prod}}_p$ または $t < LT^{\text{tr}}_p$）でフェンス外の場合は、新規手配が間に合わないため $P_{p, t} = 0$（または $R_{p, t} = 0$）に固定されます。

---

## 6. シャドウプライス（潜在価格 / ボトルネック抽出）

Clarabel の主双対内点法により得られた双対変数（Dual Variables）から、ライン能力・拠点能力・保管能力・輸送能力・総入庫の各不等式制約に対する限界価値（Shadow Price = 右辺の能力を1単位増やしたときの目的関数改善額、`marginal_value`: $\pi$）を抽出します。
- $|\pi| > 10^{-4}$ となる制約を、アクティブなボトルネック（`bottlenecks`）として出力します。

---

## 7. ポスト処理パイプライン (Post-Processing Pipeline)

連続LPの最適解 $x^*$ を実務の離散ロット制約に適合させるため、以下の5段階の決定論的ポスト処理を実行します（`solver = "milp"` ではロット整数が解に含まれるため、丸めは実質的に恒等です）。確定セル（`is_fixed` / フェンス内 / 確定購買）と、範囲の外やデプロイメントで固定した数量は、いずれの段階でもそのまま保持します：

1. **ロットサイズ丸め (`round_lp_solution`)**:
   - 各品目・拠点の最小ロット（MOQ: `min_production_qty`, `min_procurement_qty`, `min_shipping_qty`）および刻みロット（`production_lot_size`, `purchase_lot_size`, `shipping_lot_size`）に従い、連続解を切り上げ丸め（Ceiling）します。丸めの前に、$10^{-3}$ 以下の値は 0 とみなします（Clarabel は本来 0 の列に $10^{-4}$ 程度の値を残すことがあり、そのまま丸めると1単位・1ロットに化けるため。`legacy_openscm_parity` では $10^{-7}$）。切り上げは、内点法解の数値誤差で余計に切り上がらないよう $\lceil q - 10^{-6}\max(1,q)\rceil$ を用います（openSCM は単体法のため $10^{-9}$）。
   - 輸送ロットは経路ごとの値を使います。動的調達の着地と、輸送ロットを持つクォータの着地では、経路別の輸送量をロットに切り下げてから、合計が LP の入荷量を満たすまで、LP の量に最も届いていない経路から切り上げます。
   - `deployment_rule` で分け合う輸送（最小数量とロットのないもの）は、切り上げで増えた分を次の週から差し引きます。切り上げが積み重なって、拠点間の割合が崩れるのを防ぐためです。
   - 切り上げた発注が `weekly_procurement_capacity` を超える場合は、能力に収まるロット数まで減らし、警告 `procurement_clipped_to_capacity` を返します（`legacy_openscm_parity` では減らしません）。
2. **能力上限クリッピング (`clip_by_capacity`)**:
   - ロット切り上げによってライン能力または拠点能力を超過した場合、利益マージン（`price - cost`）が高い品目を優先して能力枠を割り当て、超過分をロット単位で切り詰めます。
   - 段取り時間を使う計画では、作る製法とラインごとに段取り時間を能力から引いてから割り当てます。代替ラインには、解で決めた数量を先に確保します。
3. **PMU-9b 上流供給連動クリッピング (`clip_transport_to_supply`)**:
   - 上流拠点での能力クリッピング等の結果、上流から出荷可能な実在庫よりも下流の計画補充量 $R$ が大きくなった場合、トポロジカル順序（上流 ➔ 下流）で実際に供給可能な数量以下に下流の入荷量をクリップします。まず下流の（確定でない）出荷をロット単位で削り、なお不足する場合は上流を消費する BOM 親の生産（確定でないセル）を削ります。動的調達の着地と、輸送ロットを持つクォータの着地は、経路ごとの整数出荷量を持ち、調達元ごとに引当・クリップします（`legacy_openscm_parity` では単一調達で選ばれた経路だけを見ます）。それでも不足が残る場合は警告 `firm_draw_exceeds_supply` を返します。不足が上記の誤差閾値（既定 $10^{-3}$、互換モードでは $10^{-6}$）以下なら削りません。
4. **L-10 過剰在庫クリッピング (`clip_excess_inventory`)**:
   - ロット丸め等の影響で期末在庫が安全在庫ターゲットの一定倍率（`excess_inventory_buffer_ratio`、デフォルト `1.2` 倍）を超える場合、欠品を起こさない範囲で生産ロットを1ロットずつ削減します（確定した生産セルは削りません）。
5. **週別の上限への収め直し (`limit_clip.rs`)**:
   - 5.3.1 の上限を超えた数量を、ロット単位で減らします。複数の数量で共有する上限では、切り上げで増えた量が大きいものから減らします。在庫の上限は、同じ週の入庫、次にその前の週の入庫の順に減らします。
   - 減らしたことで供給元の在庫が増える、または下流の供給が足りなくなることがあるため、3 と合わせて、変化がなくなるまで繰り返します。数量は減る方向にしか動かないので、必ず終わります。

---

## 8. openSCM 同期で追加された目的関数項（2026-11 時点）

- **供給単位コスト $v_p$**: 供給側から順に、製造（付加価値コスト＋子部品の $v$ の BOM 係数和）／拠点間補充（$\sum \text{mult}\cdot(c_{\text{route}}+v_{\text{src}})$）／購買の最小値。
- **終端在庫評価**: 評価単価は $\kappa v_p$（`terminal_inventory_value_ratio` = $\kappa$、既定 0.95、[0, 0.99] にクランプ。利益最大化で `terminal_inventory_value` があればその値、上限 $0.99 v_p$）。評価するのは最終週の安全在庫目標 $\mathrm{SS}_{p,T}$ までで、列 $V_p\in[0,\mathrm{SS}_{p,T}]$、$V_p \le I_{p,T}$ に係数 $-\kappa v_p$ を付けます。$v_p$ は上流の輸送費を含むため、全量を評価すると計画末に在庫を下流へ押し込むほど得になってしまうからです。`legacy_openscm_parity: true` では openSCM どおり最終週の在庫係数を $c^I - \kappa v_p$ とします。
- **安全在庫割れペナルティ**: $v_p>0$ のとき $\max(c^{SS},\ \min(k\,v_p,\ 0.5\,c^U))$（`ss_penalty_cost_ratio` = $k$、既定 1.0）。
- **拠点の `allocation_priority`**（コスト最小化モードのみ）: 欠品コストを $1+0.05\cdot\max(0,\ \text{max\_prio}-\text{prio}+1)$ 倍する。
- **輸送補充コスト**: 着地ごとの $\sum \text{mult}\cdot\text{route\_unit\_cost}$（正の単価、なければ `replenishment_cost`）。
- **BOM 係数**: $\text{quantity}/(1-\text{scrap})/\text{yield}$（yield は親品目の歩留まり）。

### 8.1 データ駆動で有効になる制約・変数

- **代替ライン（`line_eligibility`）**: 品目 $p$ の主ライン超過分を代替ライン $l'$ へ逃がす変数 $PA_{e,t}\ge 0$。$PA_{e,t}\le P_{p,t}$、主ラインの消費は $P-\sum PA$、代替ラインの消費は $PA/\text{eff}$（時間ベースのラインは $1/(r\,\eta\,\text{eff})$）。目的関数の追加コストは $\max(0.01,\ c_{alt}-c_{base})$、$c_{alt}=c_{base}/\text{eff}+0.01\cdot\text{rank}$。内訳は応答の `alt_line_usage`（計画列には保存されない）。
- **確定セル（`is_fixed` またはフェンス内）**: $P,R$ を確定数量に固定。確定購買（`order_release_qty` 由来）は $E_{t-LT}$ を固定し、$R$ の固定量は $\max(0, R^{firm}-A)$。実行不能のときは確定セルを $[0, qty]$ に緩め、目的関数に $-10\cdot\max(\text{shortage})$ の報酬を付けて再求解し、`firm_qty_not_feasible` の警告を返す。出力では確定数量を復元する。
- **期首ロット失効（`init_lots`）**: FEFO で需要を消費したときの週別失効見込み量を、在庫バランスの右辺に加算（`min_remaining_shelf_life_weeks` で前倒し）。
- **保管能力の UOM 換算**: 保管上限の係数を $1/\text{factor}$（`storage_capacity_uom` と `uom_factors`）。
- **ゴーストペア**: 計画行が無い供給元を、期首在庫と入荷予定だけを持つノードとして追加（`supplier_pair_missing_in_facts`）。
- **動的ソーシング（`config.dynamic_sourcing`、品目ごとには `sourcing_mode`）**: クォータ指定のない着地の全ルートを `TR` 変数にして、LP が経路を選ぶ。
- **拠点能力行**: 未割当の生産ペアが1つでもある拠点では、その拠点の全生産ペアの合計を拠点能力で制約する。

### 8.2 BOM の有効期間（`valid_from` / `valid_to`）

BOM 行 $e$（子 $c$ → 親 $q$、親の製造LT $\ell$）は、親の完成週 $t_q$ に対し、着手週 $s=\max(0,\ t_q-\ell)$ の週開始日 $w_s$ が $\text{valid\_from}_e \le w_s \le \text{valid\_to}_e$（空欄は無期限）のときだけ有効です。在庫収支の消費項 $-\text{qty}_e\,P_{q,t_q}$、需要伝播（親需要の子への引き当て）、供給単位コスト $v$ の BOM 係数和（$t_q=0$ で判定）、および後処理のクリップで同じ判定を使います。

有効な行が1つもなく、追加の製法（5.3.11）も使えない着手週の生産は、$P_{q,t_q}=0$ に固定します。確定セルの数量は残します。`legacy_openscm_parity` では固定しません。

親の生産レートと歩留まりも、着手週に有効な行の値を使います。能力の消費と子部品の所要量に反映し、供給単位コストには固定値を使います。

### 8.2.1 期間別のリードタイム（`lp_model/periods.rs`）

`lead_time_periods` は、開始週（生産開始・出荷・発注の週）$s$ のリードタイム $\ell(s)$ を変えます。週 $t$ に着くのは $s+\ell(s)=t$ を満たす最も遅い $s$ の分です。該当する $s$ がない週は、新しい数量を 0 に固定します。`goods_receipt_days` と `goods_issue_days` は、$\lceil (\text{出庫日数}+\text{入庫日数})/7 \rceil$ 週として、輸送と調達のリードタイムに先に加えます。

### 8.3 MILP 定式化（`config.solver = "milp"`）

連続LPの列・行に次を追加し、HiGHS の分枝限定法で解きます（`milp_time_limit_secs` で打ち切り、`milp_relative_gap` で相対ギャップを指定）。確定セルには変数を付けません（固定の材料消費がある品目の $Y$ を除く）。

- **ロット整数**: ロット $L>1$ のセルに整数 $Z_{p,t}\ge 0$ を追加し、$P_{p,t}=L\,Z_{p,t}$（出荷 $R$・調達 $E$ も同様）。
- **最小バッチ・セットアップ**: 二値 $Y_{p,t}$ を追加し、$P\le M\,Y$、$P\ge \text{MOQ}\cdot Y$。`setup_cost` を目的関数の $Y$ 係数に加える。
- **Big-M**: $M=\max\bigl(\min(U^{hor}_p,\ \bar P_{p,t},\ \text{cap}_{p,t}),\ \text{MOQ},\ L,\ 1\bigr)$。$U^{hor}_p$ は「外部需要＋目標在庫＋失効見込み」を BOM・輸送に沿って上流へ伝播した上限、$\text{cap}_{p,t}$ は主ライン（時間ベースなら $h\,r\,\eta$、数量ベースなら能力）または拠点能力（代替ラインのある品目は除く）。
- **セットアップ時間**: `setup_time_hours` $\tau$ を、主ラインの能力行へ $Y$ の係数として加える（時間ベースなら $\tau$、数量ベースなら $\tau\cdot\text{cap}/\text{hours}$）。代替ラインのある品目では、$Y$ の代わりにラインごとの二値 $W$ を使う。主ラインは $P-\sum_e PA_e\le M\,W_0$、代替ライン $e$ は $PA_e\le M\,W_e$ とし、それぞれのラインの能力行に加える（`legacy_openscm_parity` では主ラインだけ）。
- **固定の材料消費**: 子品目の在庫収支の行に $-\text{fixed\_quantity}\cdot Y$ を加える。この場合は $P\ge\max(\text{MOQ},1)\,Y$ とし、生産せずに材料だけを消費する解を防ぐ。
- **段取りの引き継ぎ**（`lines.setup_carryover`、`lp_model/carryover.rs`）: 上の $Z$・$Y$ の代わりに、8.3.1 の変数を使う。
- **発注の固定費**: $E\le M\,Y^E$ とし、`fixed_procurement_cost` を $Y^E$ の係数にする。
- **対象週**: `discrete_weeks` より先の週には、対応する整数・二値の変数を付けない。
- **期間ごとの分解**（`time_decomposition`）: 整数の条件を外して全期間を解いた後、早い区間から順に整数を決める。区間の中では、能力を分け合う品目をまとめ、整数を最大約150個ずつ、次の小さな問題（段階）で決める。同じ品目・拠点の整数は分けない。
  - 決定済みの整数は固定する。対象の品目と、それと能力を分け合う品目、サプライチェーンで隣り合う品目だけを、区間の前1週から後1週まで小数で計画する。他の品目と週は計画の値のまま動かさない。
  - 問題の終わりの在庫は、その時点の計画の値を目標とし、下回る量に欠品の最大単価を掛ける。終わりより後の週の出荷・生産が使う数量は、同じ単価で減らせる。
  - 区間ごとに、決めた整数を固定したまま、全品目を4週先まで小数で計画し直す。最後に全期間を計画し直す。
  - 互いに能力を分け合わず、サプライチェーンでも隣り合わない段階は、`highs_threads` の数まで同時に解く。
  - 解が無い段階は、全品目と過去の週の数量も変えられるようにして解き直す。制限時間内に良い解が無い段階は、品目を半分に分けて解き直す。
  - `improve: true` では、全週の整数が決まった後に、区間ごとに約80個の整数だけを開き、残りの整数を固定して全期間を解き直す。費用が下がった解だけを採用し、どの区間でも下がらなくなるか、制限時間になるまで繰り返す。
- 双対値が得られないため、`bottlenecks` は満杯（活動量 $\ge$ 右辺 $-10^{-4}$）の行を限界値 1.0 で返す。

### 8.3.1 段取りの引き継ぎ（`lp_model/carryover.rs`）

`setup_carryover` のラインの品目 $p$ と、週 $t=0,\dots,H-1$（$H=\min(T,\ \texttt{discrete\_weeks.setups})$）に、次の変数を使います。

- $Y_{p,t}\in\{0,1\}$: 段取りを始める。段取り費、段取り時間、固定の材料消費の係数はこの変数に付ける。
- $C_{p,t}\in\{0,1\}$: 前の週から段取りが続いている。$C_{p,H}=0$。$C_{p,0}$ は、計画の開始時点で段取り済みの品目（`lines.setup_item`）で 1、ほかの品目で 0 に固定する。
- $D_{p,t}=C_{p,t}+Y_{p,t}-C_{p,t+1}$: 段取りが週 $t$ で終わる（変数にはせず、式で使う）。
- $P_{p,t}$ は整数。丸めで能力やロットが崩れることはない。
- $F_{p,t}\ge 0$: 週 $t$ に終わる段取りで作った合計。$Q_{p,t}\ge 0$: 続いている段取りで作った累計。

制約（$M$ はその週の能力、$M^{run}$ は週 $t$ までの $M$ の合計。どちらも品目の供給の上限で抑える）:

$$
\begin{aligned}
&0\le D_{p,t},\qquad C_{p,t}+Y_{p,t}\le 1,\qquad P_{p,t}\le M\,(C_{p,t}+Y_{p,t})\\
&\textstyle\sum_p Y_{p,t}\le 1,\qquad \sum_p C_{p,t+1}\le 1,\qquad C_{p,t+1}+\sum_{q\ne p}Y_{q,t}\le 1\\
&Q_{p,t}=Q_{p,t-1}+P_{p,t}-F_{p,t},\qquad Q_{p,t}\le M^{run}\,C_{p,t+1}\\
&\max(\text{MOQ},1)\,D_{p,t}\le F_{p,t}\le M^{run}\,D_{p,t},\qquad F_{p,t}=L\,Z_{p,t}\ (L>1,\ Z\text{ は整数})
\end{aligned}
$$

$F$ と $Q$ は、最小数量、ロット、固定の材料消費のどれかがある品目だけに付けます。$F=L\,Z$ とする週は `discrete_weeks.production_lots` までです。

確定数量のある週は、計画が必ず成り立つように次のとおり扱います。

- 確定数量にも $C$ か $Y$ が必要だが、段取り時間は能力行に加えない。
- 確定数量が2品目以上ある週は、確定品目どうしの同時の開始を認める: 確定品目 $f$ ごとに $Y_{f,t}+\sum_{q:\text{非確定}}Y_{q,t}\le 1$。この週は $C_{p,t+1}+Y_{q,t}\le 1+Y_{p,t}$（$q\ne p$）とし、最後に段取りした品目の状態を引き継ぐ。
- 確定数量は $Q$ と $F$ に含めない。最後の確定週 $t_f\le t$ があるときは、$F_{p,t}\ge \text{MOQ}\,(D_{p,t}+Y_{p,s}-1)$（$t_f<s\le t$）とし、確定数量を含む段取りの最小数量を外す。

$C_{p,0}=1$ の品目では、開始前に作った数量が分からないため、開始時点から続く段取りの最小数量も同じ式で外します（最初の確定週までは $0\le s\le t$ とする）。

後処理では、解の $Y$ と $C$ から段取りの範囲を決めます。能力クリップは解の段取り時間を能力から引き、最終計画の段取り費と材料消費は段取りごとに1回数えます。部品不足や上限で数量が減ったときは、合計をロットの倍数に切り下げ（最小数量を下回れば 0）、供給との整合を取り直します。減らすのは、その段取りの後の週からです。

### 8.4 ソルバーバックエンド

| `config.solver` | 実装 | 特徴 |
| :--- | :--- | :--- |
| `lp`（既定） | Clarabel 内点法 | Pure Rust。双対値あり。小数解のため丸め後に openSCM と数ユニットずれることがある |
| `highs` | HiGHS 単体法 | 頂点解。openSCM と同じソルバーで、`tests/parity/` の7シナリオが全セル一致。双対値あり |
| `milp` | HiGHS 分枝限定法 | ロット整数・セットアップ。双対値なし |

`highs` / `milp` は `highs` cargo feature（既定で有効）が必要です。`config.highs_threads` でスレッド数を指定できます（既定 1）。

スレッド数の効果（リリースビルド、論理 12 CPU の PC、各1回）:

| 問題 | 1 スレッド | 4 スレッド | 8 スレッド |
| :--- | ---: | ---: | ---: |
| LP（250品目×26週） | 805 ms | 690 ms | 727 ms |
| MILP（9品目×5週、段取りあり） | 4.8 秒 | 4.7 秒 | － |

LP の総コストは一致しました。MILP（9品目×5週）の総コストの差は、許容ギャップ 0.5% の範囲内でした。9品目×6週では、1 スレッドは 7.6 秒で解け、4 スレッドは 8 秒の制限時間に達して総コストが 2.7% 高い計画になりました。この規模では安定した効果がないため、既定は 1 のままです。
