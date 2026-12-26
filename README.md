# scm-lp-optimizer

**Pure-Rust Multi-Period Capacitated Linear Programming (LP) Supply Chain Optimizer**  
マルチ期間・能力制約付きサプライチェーン計画（S&OP / 需給計画 / 多段階MRP展開）のための、Pure Rust 製・線形計画（LP）最適化エンジンおよびマイクロサービスです。

![SCM LP Optimizer 需給計画・稼働率・要因診断コンソール](docs/images/dashboard_overview.png)

---

## 目次 (Table of Contents)

1. [想定利用シーンと想定効果 (Target Use Cases & Expected Impact)](#1-想定利用シーンと想定効果-target-use-cases--expected-impact)
2. [概要と特徴 (Overview & Key Features)](#2-概要と特徴-overview--key-features)
3. [システムアーキテクチャと処理パイプライン (Architecture & Pipeline)](#3-システムアーキテクチャと処理パイプライン-architecture--pipeline)
4. [対象とするサプライチェーンネットワーク (Supply Chain Network Model)](#4-対象とするサプライチェーンネットワーク-supply-chain-network-model)
5. [数理最適化モデルの概要 (Mathematical Formulation Summary)](#5-数理最適化モデルの概要-mathematical-formulation-summary)
6. [実務制約を満たす5段階ポスト処理 (Post-Processing Pipeline)](#6-実務制約を満たす5段階ポスト処理-post-processing-pipeline)
7. [入出力データ仕様サマリ (Input / Output Schema)](#7-入出力データ仕様サマリ-input--output-schema)
8. [サンプルデータによる動作ウォークスルー (End-to-End Walkthrough)](#8-サンプルデータによる動作ウォークスルー-end-to-end-walkthrough)
9. [クイックスタート・実行方法 (Quick Start & Usage)](#9-クイックスタート実行方法-quick-start--usage)
10. [Google Cloud Run デプロイと Python 連携 (Cloud Run & Python Integration)](#10-google-cloud-run-デプロイと-python-連携-cloud-run--python-integration)
11. [ディレクトリ構成と詳細ドキュメント (Repository Structure & Docs)](#11-ディレクトリ構成と詳細ドキュメント-repository-structure--docs)

---

## 1. 想定利用シーンと想定効果 (Target Use Cases & Expected Impact)

### 1.1 想定利用シーン (Target Use Cases)

本エンジンは、製造業・流通業・小売業における以下のようなサプライチェーン計画業務およびシステム基盤のコアエンジンとして利用することを想定しています。

1. **週次 S&OP（Sales & Operations Planning / 生販在計画）における高速 What-If シミュレーション**
   * 需要の上振れ・下振れ、特定工場の定期修繕・突発設備停止、原材料の調達制約などが発生した際、複数のシナリオ（需要ケース × 設備能力ケース × 安全在庫方針）をリアルタイム（数ミリ秒〜数十ミリ秒）で再計算し、会議の場で即座に比較・意思決定を行うシーン。
2. **無制限 MRP（資材所要量計画）から能力制約付き計画（Finite Capacity Planning）への高度化**
   * 既存の ERP / MRP システムが出力する「設備能力や倉庫容量を考慮しない山積み要求量（無制約計画）」に対し、製造ラインの週間稼働時間上限、複数工場・複数サプライヤーへの発注配分（クォータ）、最小ロット（MOQ）・刻みロットを考慮した**実行可能な生産・補充・調達計画**へ自動変換するシーン。
3. **複数階層ネットワーク（工場 ➔ 中央倉庫 ➔ 地域DC）の在庫配置・補充計画の全体最適化**
   * 各拠点が個別に発注判断を行うことによるブルウィップ効果や拠点間の在庫偏在（あるDCでは欠品し、別のDCや工場では過剰在庫になる事象）を防ぎ、輸送リードタイム・製造リードタイム・品目別利益率（マージン）を踏まえたネットワーク全体の最適配分を算出するシーン。
4. **設備投資・残業・外注判断のためのボトルネック定量評価（Shadow Price 分析）**
   * 計画期間を通じて「どの工場・どのライン・どの週の能力が全体の供給を律速しているか」を特定し、双対変数（潜在価格: `marginal_value`）を用いて「その週のライン稼働時間を1時間増強（残業・休日出勤・外注化）すれば、欠品回避やコスト削減によって全体利益がいくら改善するか」を定量的に評価するシーン（金額として読めるのは、単価と原価のマスタを埋めた利益最大化モードだけです）。
5. **Kinaxis / SAP / Anaplan 等の商用 SCP・ERP ソリューションとの外部最適化エンジン連携（Sidecar / API 拡張）**
   * **Anaplan 等（コネクテッドプランニング・予算/S&OP基盤）との連携**: Anaplan の標準計算エンジン（Hyperblock）は多次元集計やルールベース計算に強みを持つ一方、多段階BOM・設備能力制約を伴う数理計画（LP最適化）を行うには外部ソルバー連携や追加オプションが必要となるケースにおいて、JSON / CSV インターフェース（REST API / Python スクリプト連携）を介して軽量・高速な数理最適化エンジンをアドオンするシーン。
   * **SAP（SAP S/4HANA MRP / SAP IBP）との連携**: SAP S/4HANA の標準 MRP（無限能力前提の資材所要量展開）の後段における有限能力山崩し・補充最適化エンジンとして、あるいは SAP IBP の標準ヒューリスティック計画を補完する特定事業部・特定サプライチェーン向けの高速 LP シミュレーター（SAP BTP 等からの REST API 呼び出し）として利用するシーン。
   * **Kinaxis Maestro (旧 RapidResponse) / o9 Solutions / Blue Yonder 等とのハイブリッド運用**: 全社基幹 SCP の確定計画サイクル外で行うローカル拠点・特定製品群の超高速なアドホック感度分析（数千パターンのパラメトリック実行）や、標準ヒューリスティック解と LP 厳密解（および Shadow Price によるボトルネック限界価値）のベンチマーク比較エンジンとして併用するシーン。
6. **既存の Python 製 SCM Web アプリケーションやデータパイプラインへのソルバー組み込み**
   * Streamlit / FastAPI / Django 等の Python アプリケーションや夜間バッチ処理から、C/C++ 共有ライブラリの環境依存問題や商用ソルバーの高額なライセンス制約を受けることなく、ステートレスな Cloud Run マイクロサービスまたは単一 CLI バイナリとして呼び出すシーン。

### 1.2 想定効果 (Expected Business & System Impact)

| 観点 | 従来の課題（Excel 手作業 / 無制約 MRP / Python+外部ソルバー） | `scm-lp-optimizer` 導入による想定効果 |
| :--- | :--- | :--- |
| **計画立案リードタイムと試行回数** | 週次計画の調整・山崩しに数時間〜数日を要し、1サイクルで1〜2パターンの検証が限界。 | 70品目拠点×13週の規模なら **数十ミリ秒** で求解完了（規模別の時間は [計測結果](docs/performance.md)）。対話的なUI上でのリアルタイム再計算や、数百パターンのパラメトリックな一括 What-If シミュレーションが可能。 |
| **欠品削減と在庫適正化の両立** | 欠品を防ぐために一律に過大な安全在庫を持つか、逆に能力不足を見落として直前で欠品が発生。 | 需要伝播に基づく動的安全性在庫ターゲットと多段階リードタイムを厳密に同期。高収益品目への優先能力割当により、**欠品（機会損失）の最小化と過剰在庫の抑制**を同時に達成。 |
| **現場実行可能性（ロット・能力整合）** | LP の連続解（小数）をそのまま現場に出せず、丸めると設備能力超過や上流部品不足が発生。 | 5段階ポスト処理（MOQ/刻みロット丸め ➔ 利益順の能力クリップ ➔ 上流供給連動クリップ ➔ 過剰在庫クリップ ➔ 週別の上限）により、**そのまま発注・製造指示に使える整数ロット計画**を出力。 |
| **ボトルネック可視化と意思決定の迅速化** | どこが真のボトルネックか担当者の経験と勘に依存し、残業・外注判断の投資対効果が不明確。 | 内点法の双対解（Shadow Price）を自動抽出し、**設備・倉庫・週ごとの「能力1単位あたりの限界価値」を数値化**。客観的根拠に基づく迅速な能力増強判断を実現。 |
| **既存 SCP / ERP 資産の拡張性とコスト最適化** | Kinaxis / SAP / Anaplan 等で高度な数理最適化（Optimizer）を有効化・追加契約するとライセンスやバッチ処理負荷が増大しやすい。 | 標準の JSON REST API (`POST /optimize`) と変更差分出力 (`edits`) により、**既存の SCP / ERP の画面・データモデル資産を活かしたまま、低コスト・ミリ秒単位で外部 LP 最適化機能をアドオン可能**。 |
| **システム運用・インフラ保守性** | Python 環境での CBC / GLPK / HiGHS 等のネイティブ依存エラー、プロセス起動の遅さ、コンテナ肥大化。 | **既定は Pure Rust (`clarabel`) の軽量バイナリ**。HiGHS を使う MILP / 単体法 LP は `highs` feature（既定で有効）でビルドし、`--no-default-features` なら C/C++ 依存ゼロの単一バイナリになります。 |

---

## 2. 概要と特徴 (Overview & Key Features)

`scm-lp-optimizer` は、サプライヤー・製造工場・配送センター（DC）など複数の拠点にまたがる多段階サプライチェーンにおいて、**需要を満たしつつ、製造能力・倉庫保管能力・輸送リードタイム・BOM（部品表）・安全在庫目標・ロットサイズ制約を同時に考慮した最適需給計画（生産計画・補充輸送計画・調達発注計画）** を高速に算出する汎用エンジンです。

### 主な特徴

* **計画条件の切り替え**: コスト種別ごとの重み（`cost_weights`）、制約ごとの有効・無効（`constraints`）、保管コストの計算基準（`holding_cost_basis`）を、マスタを変えずに `config` で指定できます（[データ辞書 2章](docs/data_dictionary.md#2-ソルバー設定-config-solverconfig)）。
* **品目ごとの処理の選択**: 供給元の選び方、期限切れ在庫の扱い、ロットの適用、受注残の扱い、前倒しの上限、緊急時だけ使うラインと経路などを、マスタの行ごとに選べます（[データ辞書 3.23](docs/data_dictionary.md#323-行ごとの処理の選択)）。
* **製法の選択**: 同じ品目を、部材・ライン・費用の違う複数の製法で作れます。費用で選び、能力や部材が足りないときは別の製法へ振り替えます（[データ辞書 3.24](docs/data_dictionary.md#324-追加の製法-recipes--firm_recipe_production)）。
* **需要の優先順位と納期**: 需要を区分（受注・予測、顧客グループなど）に分け、優先順位かペナルティの倍率で差をつけられます。品目別の最大遅延と、前回計画からの変動幅も指定できます。
* **供給元と物流**: 供給元の費用による選択（`dynamic_sourcing`）、生産・輸送・調達の期間別の目標配分、荷役の能力と費用、輸送手段の固定費と台数を扱います。
* **期間と数量で変わる条件**: リードタイム、生産レート、歩留まりは期間別に、単価は数量の区間別（残業、数量割引など）に指定できます。
* **3つのソルバーバックエンド（`config.solver`）**:
  * `"lp"`（既定）: Pure Rust の主双対内点法 [`clarabel`](https://crates.io/crates/clarabel)。C/C++ 依存なし・高速・双対値（Shadow Price）あり。解は内点のため小数を含み、ロット丸めで openSCM と数ユニットずれることがあります。
  * `"highs"`: HiGHS 単体法による LP。**openSCM と同じソルバー**で頂点解が得られ、`tests/parity/` の7シナリオで openSCM の計画と全セル一致します。双対値あり。`milp_time_limit_secs` は `highs` にも効きます。
  * `"milp"`: HiGHS による MILP。ロット整数 `Z`・最小バッチ/セットアップ binary `Y`（`setup_cost` / `setup_time_hours`、固定の材料消費 `fixed_quantity`、発注の固定費 `fixed_procurement_cost`）、週をまたぐ段取りの引き継ぎ（`lines.setup_carryover`、期首の段取り品目は `setup_item`）、輸送手段の台数、数量割引を厳密に扱います。整数で解く週は `discrete_weeks` で項目別に限定できます。大きな問題では、`time_decomposition` で期間ごとに分けて解けます。`milp_time_limit_secs`（既定 60）で打ち切り、その時点の最良解を返します（応答の `status` は `"optimal"` のままで、打ち切りは `run_stats.time_limit_reached` で分かります）。実行可能解が1つも見つかっていなければエラーになります（`highs` も同じ）。双対値は無く、`bottlenecks` は満杯の行を限界値 1.0 で返します。
  * `highs` / `milp` には CMake・C++ コンパイラ・libclang が必要です（`highs` feature、既定で有効）。不要な環境では `cargo build --release --no-default-features` で Clarabel のみのビルドにできます。
* **計算速度**:
  * 疎行列（CSC: Compressed Sparse Column）を Rust のメモリ上で直接構築し、プロセス起動や Python オブジェクト生成のオーバーヘッドなしに求解します。ノートPCでの求解時間は、70品目拠点×13週で約30ミリ秒、675品目拠点×26週で約3秒、2,700品目拠点×26週で約21秒です（`lp`。[計測結果](docs/performance.md)）。
* **実行インターフェースと組み込み Web コンソールを標準同梱**:
  1. **スタンドアロン CLI (`scm-lp-cli`)**: ファイルまたは標準入力（`stdin`）から JSON を受け取り、最適化結果をファイルまたは標準出力（`stdout`）へ返却します。バッチ処理やデータパイプラインへの組み込みに最適です。
  2. **ステートレス HTTP REST API サーバー & 組み込み Web コンソール (`scm-lp-server`)**: Google Cloud Run 等のコンテナ環境向けに設計された Web API サーバー（`GET /health`, `POST /optimize`, `POST /ask`, `GET /runs`, `DELETE /runs/{id}`）に加え、単一バイナリ内にビジネス向けモノトーン基調の **4画面 Web コンソール（`GET /`）** を同梱しています：
     * **画面1：全体ダッシュボード**: 工場ライン別・週別の稼働率推移と上限到達ボトルネック（Shadow Price）、拠点間輸送フロー、サプライヤー発注量、拠点別欠品サマリを一画面で可視化。
     * **画面2：SKUレベル PSI 明細ビュー**: 拠点×品目フィルタ・差分ハイライト付きの週次 PSI マトリクス（初期在庫・需要・入荷・生産・消費・出荷・期末在庫・安全在庫・欠品・発注・変更前初期値との差分）。
     * **画面3：AI 要因診断・自然言語 Q&A コンソール**: 「なぜ欠品が発生するのか？」「どこがボトルネックか？」などの自然言語質問に対し、輸送リードタイム・BOM・ライン稼働率・潜在価格の因果トレース（Deterministic Root-Cause Trace）または Gemini API 連携による根拠数値付きの診断レポートを即座に回答。
     * **画面4：データ入力**: マスタ・トランザクションの表形式編集と CSV / JSON 入出力。
* **実行の記録と取り消し**: 計算ごとに、段階別の時間・モデルの大きさ・制限時間による打ち切りの有無を応答（`run_stats`）とログに残します。計算中の一覧と取り消しは API から、取り消しは画面からもできます。
* **双対変数（Shadow Price / 潜在価格）によるボトルネック自動診断**:
  * 内点法の双対解（Dual Variables）から、製造ライン能力・倉庫保管能力・輸送ルート上限などの制約のうち「どの拠点の・どの設備の・どの週の能力が計画全体のボトルネックになっているか」および「その能力を1単位増強すると全体コスト（または利益）がいくら改善するか（限界価値: `marginal_value`）」を自動抽出します（金額として読めるのは、単価と原価のマスタを埋めた利益最大化モードだけです）。
* **LP連続緩和と実務ロット・能力制約の両立**:
  * 整数計画法（MIP）特有の計算時間爆発を避けるため、コアは連続LPとして高速に大域的最適フローを解き、直後の決定論的ポスト処理パイプラインで最小ロット（MOQ）・刻みロット（Lot Size）・利益優先度順の能力クリッピング・上下流の供給整合（PMU-9b）を厳密に保証します。

---

## 3. システムアーキテクチャと処理パイプライン (Architecture & Pipeline)

本エンジンは、入力された JSON（または CSV から変換された JSON）に対し、以下の **4段階のパイプライン** を経て最適計画と変更差分（`edits`）およびボトルネック情報（`bottlenecks`）を生成します。

```mermaid
flowchart LR
    classDef io fill:#374151,stroke:#ffffff,stroke-width:2px,color:#ffffff;
    classDef step fill:#1e40af,stroke:#ffffff,stroke-width:2px,color:#ffffff;
    classDef solver fill:#065f46,stroke:#ffffff,stroke-width:2px,color:#ffffff;

    A["<div style='color:#ffffff;'><b>入力データ (JSON / CSV)</b><br/>・マスタ (拠点/品目/BOM/輸送/設備)<br/>・初期在庫 / 確定入荷予定<br/>・週次販売需要 (facts)</div>"]:::io
    B["<div style='color:#ffffff;'><b>1. 前処理・グラフ構築 (graph.rs)</b><br/>・週次カレンダー検証 (7日等間隔)<br/>・BOM/輸送網のトポロジカルソート<br/>・下流需要のリードタイム考慮伝播<br/>・動的安全性在庫ターゲット算出</div>"]:::step
    C["<div style='color:#ffffff;'><b>2. LPモデル構築 (lp_model/)</b><br/>・決定変数 (P, R, TR, I, U, E, SS, D)<br/>・目的関数 (コスト最小化 / 利益最大化)<br/>・等式制約 (在庫収支・輸送合計)<br/>・不等式制約 (設備/保管/調達能力)</div>"]:::step
    D["<div style='color:#ffffff;'><b>3. ソルバー (solver_clarabel.rs / solver_highs.rs / milp.rs、lib.rs の SolverBackend で切替)</b><br/>・CSC疎行列への直接コンパイル<br/>・Clarabel 主双対内点法による求解<br/>・主解 (最適フロー) の抽出<br/>・双対解 (Shadow Price) の抽出</div>"]:::solver
    E["<div style='color:#ffffff;'><b>4. ポスト処理 (postprocess/)</b><br/>・Step 1: MOQ / ロットサイズ丸め<br/>・Step 2: 利益順のライン能力クリップ<br/>・Step 3: 上流供給連動クリップ (PMU-9b)<br/>・Step 4: 過剰在庫クリップ (L-10)<br/>・Step 5: 週別の上限への収め直し</div>"]:::step
    F["<div style='color:#ffffff;'><b>出力データ (JSON)</b><br/>・更新後計画 (facts)<br/>・初期計画からの変更差分 (edits)<br/>・ボトルネック潜在価格 (bottlenecks)</div>"]:::io

    A --> B
    B --> C
    C --> D
    D --> E
    E --> F
```

---

## 4. 対象とするサプライチェーンネットワーク (Supply Chain Network Model)

本エンジンは、任意の拠点階層（サプライヤー ➔ 部品工場 ➔ 組立工場 ➔ 中央倉庫 ➔ 地域DC など）および多段階 BOM を表現できます。以下は同梱サンプル（[`examples/basic_2echelon_request.json`](examples/basic_2echelon_request.json)）のネットワーク構造です。

```mermaid
flowchart LR
    classDef supplier fill:#374151,stroke:#ffffff,stroke-width:2px,color:#ffffff;
    classDef plant fill:#1e3a8a,stroke:#ffffff,stroke-width:2px,color:#ffffff;
    classDef dc fill:#065f46,stroke:#ffffff,stroke-width:2px,color:#ffffff;
    classDef customer fill:#7f1d1d,stroke:#ffffff,stroke-width:2px,color:#ffffff;

    SUP["<div style='color:#ffffff;'><b>外部サプライヤー</b><br/>原材料供給元<br/>(can_procure = true)</div>"]:::supplier

    subgraph PLANT_SUB["工場拠点: PLANT-A"]
        RAW["<div style='color:#ffffff;'><b>原材料: RAW-1</b><br/>W1 確定入荷: 100<br/>調達単価: 1.0 / ロット: 20</div>"]:::plant
        LINE["<div style='color:#ffffff;'><b>製造ライン: LINE-FG</b><br/>BOM: RAW-1 × 2.0 ➔ FG-1 × 1.0<br/>2個/時 × 90時間/週</div>"]:::plant
        FG_P["<div style='color:#ffffff;'><b>完成品: FG-1 (工場在庫)</b><br/>製造LT: 0週 / ロット: 10<br/>標準原価: 3.0</div>"]:::plant
    end

    subgraph DC_SUB["配送センター拠点: DC-EAST"]
        FG_DC["<div style='color:#ffffff;'><b>完成品: FG-1 (DC在庫)</b><br/>初期在庫: 50<br/>安全在庫基準: 0.5週分</div>"]:::dc
    end

    CUST["<div style='color:#ffffff;'><b>顧客・市場需要 (sales_qty)</b><br/>W1: 0 / W2: 100<br/>W3: 150 / W4: 120</div>"]:::customer

    SUP -->|"調達 E (調達LT: 0週)"| RAW
    RAW -->|"従属需要 (BOM 2:1)"| LINE
    LINE -->|"生産完了 P"| FG_P
    FG_P -->|"拠点間輸送 (輸送LT: 1週 / 輸送費: 0.5)"| FG_DC
    FG_DC -->|"販売出荷 (売価: 20.0)"| CUST
```

---

## 5. 数理最適化モデルの概要 (Mathematical Formulation Summary)

詳細な数式定義は [`docs/mathematical_formulation.md`](docs/mathematical_formulation.md) を参照してください。ここではモデルの中核構造を解説します。

### 5.1 主な決定変数（各拠点×品目 $p$・週 $t$）

すべて非負です（`solver = "milp"` ではロット整数・セットアップ binary を追加します）。

| 変数記号 | 意味 |
| :--- | :--- |
| $P_{p,t}$ | 週 $t$ に完成・入庫する生産量 |
| $R_{p,t}$ | 週 $t$ に着荷する拠点間補充量 |
| $E_{p,t}$ | 週 $t$ に発注する外部購買量 |
| $I_{p,t}$ | 週 $t$ 末の在庫量 |
| $U_{p,t}$ | 週 $t$ の未充足需要（欠品 / バックオーダー） |
| $SS_{p,t}$ | 週 $t$ 末の安全在庫目標の未達量 |
| $TR_{e,t}$ | 輸送ルート $e$ の週 $t$ 着の輸送量 |
| $X_{r,t}$ | 追加の製法 $r$ で作る量（$P_{p,t}$ の内数、`recipes` があるとき） |
| $D^P_{p,t}, D^R_{p,t}$ | 前回計画からの変動量（`plan_stability_lambda` > 0 のとき） |

### 5.2 目的関数とモード切替

$$
\min \sum_{p,t} \left( c^P P + c^R R + c^E E + c^I I + c^U U + c^{SS} SS \right) + \sum_{e,t} c^{tr}_e TR_{e,t} + \lambda \sum_{p,t} (D^P + D^R)
$$

実行時に **コスト最小化** と **利益最大化** を選べます。

| 実行方法 | コスト最小化 | 利益最大化 |
| :--- | :--- | :--- |
| Web コンソール | ヘッダーの「目的関数」で「コスト最小化」 | 同「利益最大化」 |
| CLI | `--objective cost` | `--objective profit` |
| JSON / REST API | `"config": {"profit_maximization": false}`（既定） | `"config": {"profit_maximization": true}` |

CLI の `--objective` は入力 JSON の `config.profit_maximization` より優先します。省略時は JSON の値を使います。

利益最大化は、需要が固定のとき「売上 −（費用 + 純単価 × 欠品）の最大化」が「費用 + 純単価 × 欠品の最小化」と同じになることを使います。違いは次のとおりです。

* 欠品1単位のコスト $c^U$ は **純単価** = max(0, 販売単価 − `variable_selling_cost`)。販売単価は `facts[].unit_price`（週別）、なければ `item_locations[].price`。どちらもなければ `shortage_penalty`。
* `variable_cost` があれば `cost` の代わりに使います（付加価値、保管費率、購買単価の代替、代替ライン、能力クリップの優先順位）。
* 最終週の在庫評価は `terminal_inventory_value`（なければコスト最小化と同じ $\kappa v$）。在庫の積み増しで利益が出ないよう、供給単位コスト $v$ の 99% を上限にします。
* 拠点の `allocation_priority` による欠品コストの割増はしません。
* 原則として安全在庫より販売を優先します（例外: 時間ベースの同じラインを生産レートの違う品目が使う場合と、BOM の員数が大きい子部品の安全在庫）。安全在庫割れペナルティは、計画期間の合計でも「利益が出る需要の最小の単位利益（純単価 − 供給単位コスト）」の半分になるように抑えます。利益の薄い品目があると全体のペナルティが小さくなり、保管費がそれを上回る品目では安全在庫を持たなくなります。

### 5.3 利益最大化とコスト最小化の必要項目 対比表

凡例: **必須** = ないと結果が金額として成り立たない（エラーにはならず、既定値で代用して警告） / 推奨 / 任意 / － = 使わない

| 項目 | 入力テーブル | コスト最小化 | 利益最大化 | 未設定時の扱い |
| :--- | :--- | :---: | :---: | :--- |
| 需要 `sales_qty` | `facts` | 必須 | 必須 | 0 |
| 週別販売単価 `unit_price` | `facts` | － | 任意 | `price` を使う |
| 販売単価 `price` | `item_locations` | 任意（欠品ペナルティの下限・クリップ順） | **必須**（全需要週に `unit_price` があれば不要） | `shortage_penalty` |
| 販売変動費 `variable_selling_cost` | `item_locations` | － | 推奨 | 0 |
| 標準原価 `cost` | `item_locations` | 推奨 | `variable_cost` がなければ必須 | `production_cost` |
| 変動原価 `variable_cost` | `item_locations` | － | 推奨 | `cost` を使う |
| 変動製造費 `variable_manufacturing_cost` | `item_locations` | 任意 | 任意 | 0 |
| 購買単価 `procurement_unit_cost` | `item_locations` | 推奨 | **必須**（購買品目。原価があれば代用） | `cost` → `procurement_cost` |
| 期末在庫評価額 `terminal_inventory_value` | `item_locations` | － | 任意 | $\kappa v$ |
| 輸送単価 `transport_cost_per_unit` | `transport_routes` | 推奨 | **必須** | `replenishment_cost` |
| 保管費 `holding_cost_rate` または `holding_cost` | `locations` | 推奨 | **必須**（どちらか） | `config.holding_cost` |
| 引当優先度 `allocation_priority` | `locations` | 任意 | － | 割増なし |
| セットアップ費 `setup_cost`（MILP） | `item_locations` | 任意 | 任意 | 0 |
| 品目別の欠品ペナルティ `shortage_penalty` | `item_locations` | 任意（`price` より優先） | － | `price` と共通の `shortage_penalty` の大きい方 |
| 欠品ペナルティ `shortage_penalty` | `config` | 使う | 単価がない場合だけ | 1000 |
| 安全在庫割れ `ss_violation_penalty` | `config` | 使う | 使う（金額ではない。利益より小さく抑える） | 100 |
| 繰越ペナルティ `backlog_penalty_per_week` | `config` | 使う | 使う（金額ではない） | 50 |
| 終端在庫比率 `terminal_inventory_value_ratio` | `config` | 使う | 評価額がない品目だけ | 0.95 |

期末在庫の評価額（$\kappa v$ または `terminal_inventory_value`）は、最終週の安全在庫目標までの在庫にだけ付きます。目標を超える在庫や、安全在庫を設定していない品目の期末在庫には付きません（`legacy_openscm_parity: true` なら openSCM と同じく期末在庫全量に付きます）。

`variable_cost` は、`cost` と同じく子部品費を含む1単位あたりの金額です。`variable_manufacturing_cost` は別に加算するので、その分を `variable_cost` に含めないでください。BOM の親子では `variable_cost` を揃えてください。

利益最大化で出る警告（`warnings[]`）:

| `code` | 内容 |
| :--- | :--- |
| `missing_cost_master` | 必須項目がなく、既定値で代用した |
| `mixed_cost_basis` | BOM の親子で `variable_cost` と `cost` が混在している |
| `terminal_value_capped` | 期末在庫評価額を上限に丸めた |

**現時点の制限**:
* 応答の `cost_summary` は費用とペナルティの内訳だけで、売上と利益の金額は出力しません。
* 安全在庫割れ・繰越・計画安定化などのペナルティは、利益最大化でも目的関数に残ります。
* ロット丸め後の能力クリップの優先順位は、週別単価ではなく `price` を使います。
* バックオーダー品目の週別単価は、最終週の未解消分にだけ反映します。

### 5.4 主要な制約条件

1. **多段階在庫バランス等式（物質収支）**:
   * 各拠点・品目・週において、「期首在庫（または前週期末在庫）＋ 当週生産入庫 $P_{l,s,t}$ ＋ 当週補充入庫 $R_{l,s,t}$ ＋ 確定入荷予定 $SR_{l,s,t}$ ＋ 欠品スラック $U_{l,s,t}$ ＝ 外部販売需要 $Dem_{l,s,t}$ ＋ BOM従属需要（親品目の生産に伴う消費量）＋ 下流拠点への輸送出荷量 ＋ 当週期末在庫 $I_{l,s,t}$」を厳密に満たします。
   * **製造リードタイム ($LT^{\text{prod}}$)・歩留まり (`yield_rate`: $\eta$)・スクラップ率 (`scrap_rate`: $s$)**: 親品目 $p$ が週 $t + LT^{\text{prod}}$ に完成するためには、週 $t$ に着手が必要であり、その時点で子品目 $c$（基準員数 `quantity`: $q$）が $\frac{q}{\eta \times (1 - s)}$ だけ消費されます。
2. **輸送ルート整合性と配分比率（Quota）制約**:
   * 下流拠点への輸送補充 $R_{l,s,t}$ は、各上流拠点からの到着輸送量 $\sum_r TR_{r,t}$ と一致します。
   * 複数の輸送ルートに `quota_pct`（配分比率）が設定されている場合、指定された比率に従って調達先を按分します。
   * `sourcing_quotas` では、生産・輸送・調達の配分を期間別の目標として指定します。累計が目標からずれた量にペナルティが付き、需要を満たすためなら配分を崩します。
3. **製造ライン能力制約（時間ベース / 数量ベース両対応）**:
   * 製造ライン $(l, \text{line})$（`line_id`）に週間稼働可能時間 `available_hours_per_week` ($H^{\text{avail}}_{l,\text{line},t}$) と BOM の時間あたり生産レート `rate_per_hour` ($r_s$) が設定されている場合は **時間ベース能力制約**（$\sum_s \frac{P_{l,s,t}}{r_s \cdot \eta_s} \le H^{\text{avail}}_{l,\text{line},t}$）を適用し、未設定の場合は **数量ベース能力制約**（$\sum_s P_{l,s,t} \le C^{\max}_{l,\text{line},t}$、`max_capacity`）を適用します。
   * 週別のカレンダー能力変更（定期修繕や休日稼働など）は `capacity_overrides` で週単位に上書き可能です。
4. **倉庫保管能力制約 (`max_storage_capacity`) & 週間調達能力制約 (`weekly_procurement_capacity`)**:
   * 拠点全体の期末在庫合計 $\sum_s I_{l,s,t} \le C^{\text{stor}}_l$（`max_storage_capacity`）、およびサプライヤーからの週間発注上限を遵守します。
5. **週別の上限と休業**:
   * 生産・発注・輸送・在庫・総入庫の上限（`quantity_limits`）、区間ごとの輸送能力（`transport_capacities`、複数品目の合計、単位換算あり）、最大ロット（`max_production_qty`、`max_shipping_qty`）、出荷・入荷・輸送の休業週（`calendar_closures`）を、ロット丸めの後も守ります。
   * **費用を払って超えられる制約**: 残業などの能力拡張（`lines.overtime_cost`、`max_overtime`）、保管能力の超過（`locations.storage_overflow_cost`）、ラインの最低稼働（`min_usage`）、品目別の最大在庫（`max_inventory_qty`）を指定できます。使った量は `capacity_deviations` と `excess_inventory_qty`、費用は `cost_summary` に出ます。
6. **需要の区分・遅延・変動幅**:
   * `demand_priority: "cost"`（既定）では区分ごとのペナルティの倍率で比べ、`"strict"` では優先順位の高い区分の欠品を先に最小にします。
   * 受注残の品目は `max_delay_weeks` を過ぎると納入をあきらめ、`lost_qty` に出します。
   * `plan_change_limits` で、前回計画からの増減の幅を制限します。
7. **荷役と輸送手段**:
   * `handling_capacities` は、拠点の入庫と出庫の合計を週別に制限します。`transport_vehicles` は、区間の車種ごとに積載量・固定費・最大台数を指定します。
   * 入庫・出庫の処理日数（`goods_receipt_days`、`goods_issue_days`）は、週に切り上げてリードタイムに加えます。
8. **有効期限と後継品**:
   * `item_locations.shelf_life_weeks` を過ぎた在庫は、廃棄するか、ペナルティを払って使い続けます（`config.expired_stock`）。
   * `substitutions` で、旧品から後継品への切り替えを指定します。旧品の残在庫を使い切ってから、後継品で需要を満たします。
9. **部分計画とデプロイメント**:
   * `planning_scope` で、計画する拠点・品目・週を絞ります。範囲の外の計画は変わりません。
   * `config.plan_mode: "deployment"` では、生産と調達を固定し、輸送だけを計画します。不足時の分け方は `deployment_rule` で選びます。
10. **確定期間フェンス（Frozen Fence）**:
   * `production_fence_weeks` や `replenishment_fence_weeks` で指定された直近の数週間については、計画値を既存の入力値に固定し、直近の現場確定計画が勝手に変更されるのを防ぎます。

---

## 6. 実務制約を満たす5段階ポスト処理 (Post-Processing Pipeline)

連続解をロット単位の計画にするため、[`src/postprocess/`](src/postprocess/mod.rs) で次の5段階を順に実行します（`solver = "milp"` では丸めは実質的に何も変えません）。確定セルはどの段階でも確定数量のままです。

| ステップ | 処理 | 内容 |
| :--- | :--- | :--- |
| 1 | ロット丸め（`rounding.rs`） | 生産・輸送・調達を、最小数量（`min_*_qty`）と刻みロット（`*_lot_size`）に合わせて切り上げます。輸送ロットは経路ごとの値を使います。切り上げた発注が週間調達能力を超える場合は、能力に収まるロット数まで減らします。 |
| 2 | 能力クリップ（`capacity_clip.rs`） | 切り上げで能力を超えた場合、単位利益（`price - cost`。利益最大化では `price - variable_selling_cost - cost`）の高い品目から能力を割り当てます。段取り時間も能力から引きます。 |
| 3 | 供給連動クリップ (PMU-9b、`transport_clip.rs`) | 上流が出荷できる量を超える下流の補充を削り、不足が残れば上流を消費する親の生産を削ります。 |
| 4 | 過剰在庫クリップ (L-10、`excess_clip.rs`) | 期末在庫が安全在庫目標 × `excess_inventory_buffer_ratio`（既定 1.2）を超える場合、欠品しない範囲で生産を減らします。 |
| 5 | 週別の上限（`limit_clip.rs`） | 丸めで上限を超えた数量をロット単位で減らし、供給との整合を取り直します。上限の指定があるときだけ実行します。 |

---

## 7. 入出力データ仕様サマリ (Input / Output Schema)

全フィールドの型・デフォルト値・業務上の意味については [`docs/data_dictionary.md`](docs/data_dictionary.md) に網羅されています。

### 7.1 リクエスト JSON (`OptimizeRequestPayload`) の構成要素

| トップレベルキー | 必須 | 説明 |
| :--- | :---: | :--- |
| `config` | 任意 | ソルバーの重み係数・動作フラグ（欠品ペナルティ、安全在庫ペナルティ、利益最大化の切替 `profit_maximization` など）。省略時は標準デフォルト値が適用されます。 |
| `facts` | **必須** | 拠点 (`location`) × 品目 (`sku`) × 週 (`week_start`: `YYYY-MM-DD`) ごとのトランザクションレコード。販売需要 (`sales_qty`) や既存の生産/補充計画値を保持します。**週次カレンダーは7日等間隔である必要があります。** |
| `item_locations` | 推奨 | 拠点×品目マスタ。外部調達可否 (`can_procure`)、製造LT (`production_lt`)、調達LT (`procurement_lt_weeks`)、各種最小ロット・刻みロット、売価 (`price`)、原価 (`cost`)、調達単価 (`procurement_unit_cost`)、利益最大化用の `variable_selling_cost` / `variable_cost` / `terminal_inventory_value` 等を定義します。 |
| `bom` | 任意 | 部品表マスタ。製造拠点 (`target_location`)、親品目 (`parent_sku`)、子品目 (`child_sku`)、構成員数 (`quantity`)、使用ライン (`line_id`)、時間あたり生産レート (`rate_per_hour`)、歩留まり (`yield_rate`)、スクラップ率 (`scrap_rate`)、有効期間 (`valid_from` / `valid_to`: 親の着手週が範囲内の行のみ有効) を定義します。 |
| `transport_routes` | 任意 | 拠点間輸送ルートマスタ。出荷元 (`from_location`)、入荷先 (`to_location`)、品目 (`sku`)、輸送LT (`transport_lt`)、単位輸送費 (`transport_cost_per_unit`)、輸送ロット、配分比率 (`quota_pct`) を定義します。 |
| `line_eligibility` | 任意 | 代替ライン（`location` / `sku` / `line_id` / `efficiency_rate` / `usage`）。主ラインの超過分を代替ラインへ逃がす変数 `PA` を追加し、内訳は `alt_line_usage` に返します。 |
| `recipes` / `firm_recipe_production` | 任意 | 追加の製法（部材は `bom.recipe_id` で指定）/ 確定した生産のうち追加の製法で作る分。 |
| `uom_factors` | 任意 | 品目の UOM 換算係数（`sku` / `uom` / `factor`）。`locations[].storage_capacity_uom` と組み合わせて保管能力の消費係数を決めます。 |
| `init_lots` | 任意 | 期首ロット（`location` / `sku` / `qty` / `expiry_week`）。FEFO で週別の失効見込みを在庫収支に反映します。`init_inventory` が無いペアは合計が期首在庫になります。 |
| `lines` | 任意 | 製造ライン能力マスタ。拠点 (`location`)、ラインID (`line_id`)、最大能力 (`max_capacity`)、週間稼働時間 (`available_hours_per_week`) を定義します。 |
| `locations` | 任意 | 拠点マスタ。単位保管コスト (`holding_cost`)、原価比例保管費率 (`holding_cost_rate`)、倉庫最大保管能力 (`max_storage_capacity`) を定義します。 |
| `init_inventory` | 任意 | 計画開始時点（Week 0 期首）の拠点×品目別初期在庫量 (`qty`)。 |
| `scheduled_receipts` | 任意 | すでに発注・出荷済みで、特定の週 (`due_week`) に到着予定の確定入荷レコード (`qty`)。 |
| `capacity_overrides` | 任意 | 特定の拠点・ライン・週における製造能力上限の一時変更（カレンダー例外）。 |
| `quantity_limits` | 任意 | 生産・発注・輸送・在庫・総入庫の週別の上限（在庫と総入庫は下限も）。 |
| `transport_capacities` | 任意 | 出荷元と着地の区間ごとの週間輸送能力。 |
| `calendar_closures` | 任意 | 出荷・入荷・輸送を休む週。 |
| `demand_classes` / `demand_details` | 任意 | 需要の区分（受注・予測、顧客グループなど）と内訳。区分ごとに優先順位か欠品ペナルティの倍率を変えます。 |
| `plan_change_limits` | 任意 | 前回計画からの変動幅の上限。 |
| `handling_capacities` / `transport_vehicles` | 任意 | 拠点の荷役能力 / 輸送手段の積載量と1台あたりの固定費。 |
| `sourcing_quotas` | 任意 | 生産・輸送・調達の目標配分（期間別、ペナルティ付き）。 |
| `lead_time_periods` / `cost_tiers` | 任意 | 期間別のリードタイム / 数量別の単価。 |
| `substitutions` | 任意 | 旧品から後継品への切り替え。 |
| `planning_scope` | 任意 | 計画する拠点・品目・週の範囲。範囲の外は `facts` の数量のまま。 |
| `backorder_skus` | 任意 | 未充足を翌週へ繰り越す（バックオーダー扱いの）品目コードの一覧。拠点ごとに変えるには `item_locations.demand_policy` を使います。 |

### 7.2 レスポンス JSON (`OptimizeResponsePayload`) の構成要素

| トップレベルキー | 型 | 説明 |
| :--- | :--- | :--- |
| `status` | `String` | `"optimal"`。エラー時は HTTP 400 とともに `"error"` を返します。 |
| `elapsed_ms` | `u64` | 前処理からポスト処理完了までの総実行時間（ミリ秒）。 |
| `facts` | `Array` | 入力された `facts` 全行に対し、最適化後の `production_qty`（生産入庫量）、`replenishment_qty`（補充入庫量）、`production_request`（製造着手指示量）、`replenishment_request`（補充出荷指示量）、`order_release_qty`（外部発注指示量）を反映した完全な計画テーブル。 |
| `edits` | `Array` | 入力時の `facts` から値が変化したセルのみを抽出した差分リスト。呼び出し側システム（DBやUI）での差分更新（Delta Update）に利用できます。 |
| `warnings` | `Array` | モデル警告（`code` / `location` / `sku` / `week` / `message`）。`code` の一覧は [データ辞書](docs/data_dictionary.md#4-出力ルート構造-optimizeresponsepayload) を参照。 |
| `alt_line_usage` | `Array` | 代替ラインへの割当内訳（ロットに丸める前。計画列には保存されない）。最終計画の内訳は `line_utilizations` にある。 |
| `recipe_production` | `Array` | 最終計画のうち、追加の製法で作る分。次の計画の `firm_recipe_production` に渡せます。 |
| `cost_summary` | `Object` | 総コストと種別ごとの内訳。ソルバーの解（`solver_solution`）と最終計画（`final_plan`）の両方。項目は [データ辞書](docs/data_dictionary.md#41-総コストと内訳-cost_summary) を参照。 |
| `capacity_deviations` | `Array` | 能力の拡張（残業など）、保管能力の超過、最低稼働の未達。ライン・拠点と週ごとの量と費用。 |
| `demand_fulfillment` / `handling_loads` / `vehicle_usage` / `sourcing_shares` / `substitution_flows` | `Array` | 需要区分別の充足、荷役量、輸送手段の台数、供給元ごとの割合、品目の代替。 |
| `run_stats` | `Object` | 実行の番号、モデルの大きさ、段階別の時間、制限時間による打ち切りの有無、MILP の最良値との差、メモリの最大値。 |
| `line_utilizations` / `transport_flows` / `sku_psi_details` / `root_causes` | `Array` | ライン稼働率、輸送フロー、拠点×品目×週の PSI 明細、欠品の原因診断。 |
| `bottlenecks` | `Array` | 能力上限に達して計画を制約している設備・倉庫・週のリスト。`description`（制約の名称）と `marginal_value`（双対変数＝能力を1単位増やした際の目的関数改善額）を含みます。 |

---

## 8. サンプルデータによる動作ウォークスルー (End-to-End Walkthrough)

[`examples/basic_2echelon_request.json`](examples/basic_2echelon_request.json) を実際に実行した結果です。全出力は [`examples/basic_2echelon_response.json`](examples/basic_2echelon_response.json) にあります。

### 8.1 シナリオ設定
* 工場 `PLANT-A`: 原材料 `RAW-1`（Week 1 に確定入荷 `100`、調達LT `0週`、20個ロット）を調達し、ライン `LINE-FG`（`2個/時` × `90時間/週`）で完成品 `FG-1`（BOM: 1個につき `RAW-1` 2個、10個ロット）を生産。
* 配送センター `DC-EAST`（初期在庫 `50`、安全在庫 `0.5週分`）へ輸送リードタイム **1週** で補充。
* `DC-EAST` の需要: Week 1 から順に `0` / `100` / `150` / `120`。

### 8.2 最適化結果

| 拠点 | 品目 | 週 (`week_start`) | 販売需要 | 生産量 | 輸送入荷 | 発注 | 期末在庫 |
| :--- | :--- | :--- | ---: | ---: | ---: | ---: | ---: |
| `DC-EAST` | `FG-1` | `2026-01-05` | 0 | 0 | 0 | 0 | 50 |
| `DC-EAST` | `FG-1` | `2026-01-12` | 100 | 0 | 130 | 0 | 80 |
| `DC-EAST` | `FG-1` | `2026-01-19` | 150 | 0 | 140 | 0 | 70 |
| `DC-EAST` | `FG-1` | `2026-01-26` | 120 | 0 | 110 | 0 | 60 |
| `PLANT-A` | `FG-1` | `2026-01-05` | 0 | 130 | 0 | 0 | 0 |
| `PLANT-A` | `FG-1` | `2026-01-12` | 0 | 140 | 0 | 0 | 0 |
| `PLANT-A` | `FG-1` | `2026-01-19` | 0 | 110 | 0 | 0 | 0 |
| `PLANT-A` | `FG-1` | `2026-01-26` | 0 | 0 | 0 | 0 | 0 |
| `PLANT-A` | `RAW-1` | `2026-01-05` | 0 | 0 | 0 | 160 | 0 |
| `PLANT-A` | `RAW-1` | `2026-01-12` | 0 | 0 | 0 | 280 | 0 |
| `PLANT-A` | `RAW-1` | `2026-01-19` | 0 | 0 | 0 | 220 | 0 |
| `PLANT-A` | `RAW-1` | `2026-01-26` | 0 | 0 | 0 | 0 | 0 |

欠品・安全在庫割れ・能力ボトルネックはありません。このサンプルは利益が十分にあるため、`--objective cost` と `--objective profit` で同じ計画になります。

最終計画のコスト（`cost_summary.final_plan`）:

| 生産 | 調達 | 輸送 | 在庫保管 | 期末在庫の評価 | 合計 |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 380.00 | 660.00 | 190.00 | 208.00 | -153.78 | 1,284.22 |

### 8.3 能力不足のときの出力例

ラインを `max_capacity: 100`（`available_hours_per_week: 50`）に絞ると、Week 4 の需要が 20個欠品し、次の `bottlenecks` が出ます。

```json
"bottlenecks": [
  { "description": "Line Time Capacity at PLANT-A (LINE-FG) in Week 2026-01-05", "marginal_value": -1993.0 },
  { "description": "Line Time Capacity at PLANT-A (LINE-FG) in Week 2026-01-12", "marginal_value": -1794.6 },
  { "description": "Line Time Capacity at PLANT-A (LINE-FG) in Week 2026-01-19", "marginal_value": -1596.2 }
]
```

`marginal_value` は、その制約の右辺（時間ベースなら稼働時間）を1単位増やしたときの目的関数の変化です。コスト最小化の欠品ペナルティは金額ではない重み（既定 1000）を含むため、金額の改善額としては読めません。

---

## 9. クイックスタート・実行方法 (Quick Start & Usage)

### 9.1 前提条件
* **Rust ツールチェーン**: Rust 1.85 以上（`rustup` 経由でのインストールを推奨）
* **HiGHS バックエンド用（既定ビルド）**: CMake、C++ コンパイラ（Windows は MinGW / WinLibs、Linux は `build-essential`）、libclang（`LIBCLANG_PATH`）。Windows(gnu) では実行時に `libstdc++-6.dll` / `libgcc_s_seh-1.dll` / `libwinpthread-1.dll` を実行ファイルと同じフォルダに置いてください。不要なら `--no-default-features`。
  * Windows(gnu) で `highs-sys` のビルドが `'stdint.h' file not found` で止まる場合は、MinGW のヘッダを libclang に渡します: `BINDGEN_EXTRA_CLANG_ARGS="--target=x86_64-w64-mingw32 -I<MinGW>/x86_64-w64-mingw32/include"`。
* Windows(gnu) で `highs-sys` のリンクが `cannot find crt2.o` で失敗する場合は、rustup 同梱の self-contained MinGW が先に使われています。WinLibs の `mingw64\bin` を PATH の先頭に置いてください。
* **Python 3.9 以上**（任意：CSV テンプレートから JSON への変換スクリプト [`templates/csv_to_json.py`](templates/csv_to_json.py) を使用する場合のみ。外部パッケージ不要）

### 9.2 ビルドと自動テストの実行

```bash
# 全テストスイート（ゴールデンテスト・能力ボトルネック検証・週次カレンダー検証等）の実行
cargo test

# リリースバイナリ（scm-lp-cli, scm-lp-server）のビルド
cargo build --release --bins

# HiGHS なし（Pure Rust のみ）でのビルド・テスト
cargo build --release --bins --no-default-features
cargo test --no-default-features
```

openSCM との数値パリティ固定テストは `tests/parity_test.rs`（`tests/parity/*.json`）です。フィクスチャは、環境変数 `OPENSCM_BACKEND` に openSCM の `backend` フォルダを指定し、openSCM の venv で `tests/parity/gen_parity.py` を実行すると再生成できます。パリティテストは `legacy_openscm_parity: true`（openSCM 互換モード）で実行します。`tests/scm_fixes_test.rs` は、互換モードでない既定の挙動（輸送フローの経路配分、解の誤差の扱い、期末在庫評価の上限）の回帰テストです。

GitHub へのプルリクエストと `master` への反映のたびに、HiGHS あり・なしのテストと Docker イメージのビルドを自動で実行します（`.github/workflows/ci.yml`）。

ビルド完了後、`target/release/` 配下に以下の2つの実行ファイルが生成されます：
* `scm-lp-cli`（Windows では `scm-lp-cli.exe`）
* `scm-lp-server`（Windows では `scm-lp-server.exe`）

### 9.3 Web コンソール & REST API サーバーの起動 (`scm-lp-server`)

```bash
# Web コンソール & API サーバーの起動（デフォルト: http://localhost:8080/）
cargo run --release --bin scm-lp-server
```

ブラウザで **`http://localhost:8080/`** を開くと、サンプルシナリオまたは任意の JSON ファイルを読み込んで最適化を実行します。次の4画面を使えます。ヘッダーで目的関数（コスト最小化 / 利益最大化）とソルバー（LP / LP 単体法 / MILP）を選べます：
1. **画面1：全体ダッシュボード**（生産工場ライン別・週別稼働率、拠点間輸送フロー、サプライヤー発注量、欠品サマリ）
2. **画面2：SKUレベル PSI 明細ビュー**（拠点×品目フィルタ・差分ハイライト付きの週次 PSI マトリクス）
3. **画面3：AI 要因診断・自然言語 Q&A コンソール**（「なぜ欠品が発生するのか？」等の自然言語質問に対する数理因果トレース & Gemini 連携回答）
4. **画面4：データ入力**（マスタ 13 表・トランザクション 11 表を表形式で追加・編集・削除）

画面4の使い方:
* 入力内容はブラウザ（`localStorage`）に自動保存されます。サーバーには保存しません。再読込すると保存データを自動で読み込みます。保存できるのは1件だけで、サンプルシナリオを選んでから編集すると上書きされます。ブラウザのデータを消した場合も失われるので、残したいデータは JSON 保存してください。
* 表ごとに CSV を読込・出力できます。列名は `templates/csv/` と同じです。読込は表全体を置き換えます。
* 「新規（空データ）」で白紙から作成できます。`*` は必須列、`(利益)` は利益最大化だけで使う列です。
* `planning_scope`、`backorder_skus` と、目的関数・ソルバー以外の `config` は「入力JSON編集」で変更します。

### 9.4 CLI モードでの実行 (`scm-lp-cli`)

```bash
# 1. 入力ファイルと出力ファイルを指定して実行
./target/release/scm-lp-cli \
  --input examples/basic_2echelon_request.json \
  --output my_response.json

# 2. 標準入力 (stdin) から受け取り、標準出力 (stdout) へ JSON を出力
./target/release/scm-lp-cli --input examples/basic_2echelon_request.json

# 3. 利益最大化で実行（コスト最小化は --objective cost）
./target/release/scm-lp-cli --input examples/basic_2echelon_request.json --objective profit
```

**実行ログ**: CLI とサーバは、計算ごとに1行の JSON を書けます。品目名と数量は、`debug` のエラー文にだけ含まれます。

| 環境変数 | 内容 |
| :--- | :--- |
| `SCM_LP_LOG` | `off` / `error` / `warn` / `info` / `debug`。既定はサーバが `info`、CLI が `off` |
| `SCM_LP_LOG_FILE` | 追記するファイル。未設定なら標準エラー出力 |

### 9.5 Excel / CSV テンプレートを用いたワークフロー

JSON を直接記述する代わりに、`templates/csv/` フォルダ内の CSV ファイル群を表計算ソフト（Excel / Google スプレッドシート等）で編集し、同梱の Python スクリプトでリクエスト JSON に一括変換できます。

```bash
# Step 1: CSV ディレクトリからリクエスト JSON を生成
python templates/csv_to_json.py \
  --csv-dir templates/csv \
  --output request_from_csv.json

# Step 2: 生成された JSON を CLI で最適化
./target/release/scm-lp-cli \
  --input request_from_csv.json \
  --output response_from_csv.json
```

`templates/csv/` には以下の27ファイルが用意されています：
* [`config.json`](templates/csv/config.json): ソルバー設定パラメータ
* [`facts.csv`](templates/csv/facts.csv): 週次販売需要・計画テーブル
* [`item_locations.csv`](templates/csv/item_locations.csv): 拠点×品目マスタ（LT・ロット・単価・原価・販売変動費・調達可否）
* [`bom.csv`](templates/csv/bom.csv): 部品表（親品目・子品目・員数・ライン・生産レート・歩留まり）
* [`transport_routes.csv`](templates/csv/transport_routes.csv): 拠点間輸送ルート（輸送LT・輸送コスト・ロット・配分比率）
* [`lines.csv`](templates/csv/lines.csv): 製造ライン能力マスタ
* [`locations.csv`](templates/csv/locations.csv): 拠点保管費・倉庫容量マスタ
* [`init_inventory.csv`](templates/csv/init_inventory.csv): 期首初期在庫
* [`scheduled_receipts.csv`](templates/csv/scheduled_receipts.csv): 確定入荷予定
* [`capacity_overrides.csv`](templates/csv/capacity_overrides.csv): 週別ライン能力オーバーライド
* [`quantity_limits.csv`](templates/csv/quantity_limits.csv): 週別の数量の上下限
* [`transport_capacities.csv`](templates/csv/transport_capacities.csv): 区間ごとの輸送能力
* [`calendar_closures.csv`](templates/csv/calendar_closures.csv): 休業週
* [`line_eligibility.csv`](templates/csv/line_eligibility.csv): 代替ライン
* [`recipes.csv`](templates/csv/recipes.csv): 追加の製法
* [`firm_recipe_production.csv`](templates/csv/firm_recipe_production.csv): 確定した生産のうち追加の製法で作る分
* [`uom_factors.csv`](templates/csv/uom_factors.csv): 保管単位の換算係数
* [`init_lots.csv`](templates/csv/init_lots.csv): 期首ロット（失効週）
* [`demand_classes.csv`](templates/csv/demand_classes.csv): 需要区分
* [`demand_details.csv`](templates/csv/demand_details.csv): 需要の区分別の内訳
* [`plan_change_limits.csv`](templates/csv/plan_change_limits.csv): 変動幅の上限
* [`handling_capacities.csv`](templates/csv/handling_capacities.csv): 荷役能力
* [`transport_vehicles.csv`](templates/csv/transport_vehicles.csv): 輸送手段
* [`sourcing_quotas.csv`](templates/csv/sourcing_quotas.csv): 供給元の配分
* [`lead_time_periods.csv`](templates/csv/lead_time_periods.csv): 期間別のリードタイム
* [`cost_tiers.csv`](templates/csv/cost_tiers.csv): 数量別の単価
* [`substitutions.csv`](templates/csv/substitutions.csv): 後継品への切り替え

部分計画をするときは、同じフォルダに `planning_scope.json` を置きます（形式は [データ辞書 3.22](docs/data_dictionary.md#322-部分計画とデプロイメント-planning_scope--configplan_mode)）。

---

## 10. Google Cloud Run デプロイと Python 連携 (Cloud Run & Python Integration)

より詳細な手順や IAM 認証設定については [`docs/cloud_run_deployment.md`](docs/cloud_run_deployment.md) を参照してください。

### 10.1 Docker コンテナのビルドとローカル起動

同梱の [`Dockerfile`](Dockerfile) はマルチステージビルド（`rust:1.85-slim-bookworm` ➔ `debian:bookworm-slim`）を採用しており、最小限のランタイムイメージを生成します。

```bash
# コンテナイメージのビルド
docker build -t scm-lp-optimizer:latest .

# ポート 8080 でコンテナを起動
docker run --rm -p 8080:8080 -e PORT=8080 scm-lp-optimizer:latest
```

### 10.2 エンドポイント仕様

* **`GET /`**: 組み込み 4画面 Web コンソール（全体ダッシュボード / SKUレベル PSI 明細 / AI 要因診断 Q&A / データ入力）
* **`GET /examples`**: 画面のサンプルシナリオ（JSON）
* **`GET /health`**: ヘルスチェック用エンドポイント。版数と、このビルドで使える `config.solver` の値を返します（CLI では `--version`）
  ```json
  {"engine": "clarabel-pure-rust", "service": "scm-lp-optimizer", "solvers": ["lp", "highs", "milp"], "status": "ok", "version": "0.1.0"}
  ```
* **`POST /optimize`**: 最適化実行エンドポイント（最大ペイロードサイズ: 64 MB）
  * Request Body: `OptimizeRequestPayload` JSON
  * Response Body (HTTP 200): `OptimizeResponsePayload` JSON（項目は 7.2 を参照）
  * Response Body (HTTP 400): 入力検証エラー（週次軸の不整合など）の詳細メッセージ
  * Response Body (HTTP 409): 取り消した計算。`status` は `"cancelled"`
  * 要求ヘッダ `X-Run-Id`（任意、16〜64 文字の英数字とハイフン）: 計算の番号。省略するとサーバが決めます。応答の同じヘッダで返します
* **`GET /runs`**: 実行中の計算の一覧。サーバと同じ端末からだけ使えます。`SCM_LP_ADMIN_TOKEN` を設定すると、`Authorization: Bearer <トークン>` を付けた要求だけが使えます
* **`DELETE /runs/{id}`**: 計算の取り消し。番号を知っていれば取り消せます（受け付けると 202、該当がなければ 404）。Clarabel は、実行中の求解が1回終わってから止まります
* **`POST /ask`**: 自然言語による欠品・ボトルネック要因診断エンドポイント
  * Request Body: `AskRequestPayload` JSON（`question`, `request`, 任意で `response`, `gemini_api_key`）
  * Response Body (HTTP 200): `AskResponsePayload` JSON（`engine`, `answer_markdown`, `matched_diagnostics`, `suggested_actions`, `related_skus`）。Gemini は `gemini_api_key` か環境変数 `GEMINI_API_KEY` がある場合に使います

### 10.3 Python（openSCM 等）からの呼び出しコード例

```python
import json
import urllib.request

CLOUD_RUN_URL = "http://localhost:8080/optimize"  # または Cloud Run の https://...a.run.app/optimize

with open("examples/basic_2echelon_request.json", "rb") as f:
    payload_bytes = f.read()

req = urllib.request.Request(
    CLOUD_RUN_URL,
    data=payload_bytes,
    headers={"Content-Type": "application/json"},
    method="POST",
)

with urllib.request.urlopen(req, timeout=60) as resp:
    result = json.loads(resp.read().decode("utf-8"))

print(f"Status: {result['status']}, Elapsed: {result['elapsed_ms']} ms")
print(f"Changed cells (edits): {len(result['edits'])}")
for b in result["bottlenecks"]:
    print(f"Bottleneck: {b['description']} (Shadow Price: {b['marginal_value']})")
```

---

## 11. ディレクトリ構成と詳細ドキュメント (Repository Structure & Docs)

```text
scm-lp-optimizer/
├── Cargo.toml                         # Rust パッケージ・依存クレート定義
├── Dockerfile                         # Google Cloud Run 用マルチステージ Dockerfile
├── README.md                          # 本ドキュメント
├── src/
│   ├── lib.rs                         # ライブラリエントリポイント (run_optimization・SolverBackend 切替・確定セル緩和の再求解)
│   ├── schema.rs                      # 入出力 JSON データモデル (Serde 構造体・デフォルト値)
│   ├── run.rs                         # 実行の記録・ログ・取り消し
│   ├── cost_items.rs                  # 費用項目の一覧（名前・分類・重み）
│   ├── lookups.rs                     # マスタ辞書構築・ロット丸め・能力カレンダー展開
│   ├── graph.rs                       # トポロジカル順序・需要伝播・安全在庫目標・入荷バケット化
│   ├── lp_model/                      # LPモデル構築・目的関数・等式/不等式制約の定式化
│   │   ├── mod.rs                     # 共通型・定数・LpModel ヘルパー（引当週 drawn_weeks、BOM/輸送の引当、能力カレンダー参照）
│   │   ├── cost.rs                    # 付加価値コスト・ペアコスト・利益警告・供給単位コスト計算
│   │   ├── builder.rs                 # バックエンド非依存 LP モデル構築 (build_lp_model)
│   │   ├── discrete.rs                # MILP の固定量・固定費と、整数で解く週の設定
│   │   ├── carryover.rs               # 週をまたぐ段取りの引き継ぎ（MILP）
│   │   ├── soft.rs                    # 費用を払って超えられる制約（能力拡張・最低稼働・最大在庫・安全在庫の設定）
│   │   ├── limits/                    # 週別の上限・輸送能力・休業週・変動幅（検査・読み取り・確定数量との調整・制約行）
│   │   ├── demand.rs                  # 需要区分・優先順位・最大遅延
│   │   ├── options.rs                 # マスタの行ごとの処理の選択（ItemOptions）
│   │   ├── sourcing.rs                # 供給元の配分
│   │   ├── logistics.rs               # 荷役・輸送手段・入出庫の処理日数
│   │   ├── periods.rs                 # 期間別のリードタイム・生産レート・歩留まり
│   │   ├── recipes.rs                 # 追加の製法（検査・変数・制約行・費用）
│   │   ├── tiers.rs                   # 数量別の単価
│   │   ├── shelf_life.rs              # 有効期限
│   │   ├── substitution.rs            # 後継品への切り替え
│   │   ├── freeze.rs                  # 部分計画とデプロイメントで固定する数量
│   │   ├── lp.rs                      # 組み立て中の LP（列・制約行の追加、FormulatedLp）
│   │   ├── objective.rs               # 目的関数の係数・期末在庫の価値・計画の安定化
│   │   ├── balance.rs                 # 在庫収支の制約
│   │   ├── capacity.rs                # ライン・拠点・保管の能力、安全在庫、代替ライン
│   │   ├── routes.rs                  # 経路別の輸送量（動的調達）
│   │   └── formulator.rs              # 疎行列 LP の組み立て・確定セル緩和 (formulate_lp / apply_relax_firm)
│   ├── solver_clarabel.rs             # Clarabel CSC疎行列変換・求解・双対変数抽出（SolveResult 定義）
│   ├── solver_highs.rs                # HiGHS の呼び出し（単体法・分枝カット、前の解からの再求解: HighsRun）
│   ├── solver_highs_missing.rs        # HiGHS なしのビルドで使う代わり
│   ├── milp.rs                        # MILP の定式化（ロット Z / セットアップ Y）
│   ├── report.rs                      # 解の警告（確定セル未達・内訳非保存）と代替ライン使用量 (alt_line_usage)
│   ├── postprocess/                   # LP解 → 整数計画への後処理パイプライン
│   │   ├── mod.rs                     # パイプライン (extract_postprocess_output)・facts への書き戻し
│   │   ├── rounding.rs                # ロット丸め・確定セル復元・輸送量の初期化
│   │   ├── makers.rs                  # 製法ごとの生産量
│   │   ├── lanes.rs                   # 調達元ごとの引当（動的調達は経路別の出荷表）
│   │   ├── runs.rs                    # 週をまたぐ段取りの範囲と、ロットへの切り下げ
│   │   ├── capacity_clip.rs           # ライン/拠点能力クリップ（数量・時間モード共通、代替ライン溢れ）
│   │   ├── transport_clip.rs          # 上流供給連動クリップ (PMU-9b)
│   │   ├── excess_clip.rs             # 過剰在庫クリップ (L-10)
│   │   ├── limit_clip.rs              # 週別の上限への収め直し
│   │   └── substitution.rs            # 最終計画での代替量の計算
│   ├── analytics/                     # 計画分析
│   │   ├── mod.rs                     # ライン別週次稼働率・輸送フロー・SKU別PSI明細
│   │   ├── costs.rs                   # 総コストと内訳 (cost_summary)
│   │   ├── deviations.rs              # 能力の拡張・超過・未達 (capacity_deviations)
│   │   ├── demand.rs                  # 需要区分別の充足 (demand_fulfillment)
│   │   ├── logistics.rs               # 荷役量・台数・配分の実績
│   │   └── diagnosis.rs               # 欠品・安全在庫割れの上流因果トレースと What-If アクション
│   ├── qa.rs                          # 自然言語Q&A（質問意図・対象の判定、節ごとの Markdown 生成）& Gemini連携
│   ├── ui/                            # 4画面 Web コンソール UI（ビルド時に1ページにまとめて実行ファイルに組み込む）
│   └── bin/
│       ├── cli.rs                     # CLI バイナリ (scm-lp-cli)
│       ├── server.rs                  # HTTP REST & Web UI サーバーバイナリ (scm-lp-server)
│       └── examples.json              # GET /examples で返す画面用サンプルシナリオ
├── docs/
│   ├── images/
│   │   └── dashboard_overview.png     # Web コンソール画面スクリーンショット
│   ├── mathematical_formulation.md    # 数理最適化モデル・定式化・ポスト処理の詳細解説
│   ├── data_dictionary.md             # 入出力マスタ・トランザクション全項目リファレンス
│   ├── sap_apo_snp_gap_analysis.md    # SAP APO SNP オプティマイザとの機能比較
│   ├── performance.md                 # 規模別・ソルバー別の計算時間
│   ├── speedup_techniques.md          # 高速化の手法と効果
│   └── cloud_run_deployment.md        # Cloud Run デプロイ手順・Python連携ガイド
├── examples/
│   ├── benchmark.rs                   # 計算時間の計測 (cargo run --release --example benchmark)
│   ├── basic_2echelon_request.json    # サンプル入力（原材料調達 -> 工場製造 -> DC輸送の4週間計画）
│   └── basic_2echelon_response.json   # サンプル出力（上記サンプルの最適化結果）
├── templates/
│   ├── request_template.json          # 全項目入りの JSON 入力テンプレート
│   ├── csv_to_json.py                 # CSV群から入力JSONを生成する変換スクリプト（標準ライブラリのみ）
│   └── csv/                           # 表計算ソフト (Excel等) 用の CSV 入力テンプレート一式
└── tests/
    ├── golden_test.rs                 # 統合テストスイート（ゴールデン5ケース）
    ├── openscm_sync_*_test.rs         # openSCM 同期機能（目的関数・代替ライン・確定セル・MILP・BOM期間 等）
    ├── milp_solver_test.rs            # MILP ソルバーの停止・時間制限
    ├── profit_objective_test.rs       # 利益最大化モード
    ├── parity_test.rs                 # openSCM との数値パリティ（7シナリオ、互換モード）
    ├── master_flags_test.rs           # マスタの行ごとの処理の選択
    ├── recipes_test.rs                # 追加の製法（乱数検査、別の拠点で表した計画との比較を含む）
    ├── limits_test.rs                 # 週別の上限・輸送能力・最大ロット・休業週
    ├── route_lots_and_caps_test.rs    # 経路別の輸送ロット・配分と動的調達の併用・調達能力
    ├── psi_balance_test.rs            # PSI 明細の収支
    ├── cost_summary_test.rs           # 総コストと内訳
    ├── fixed_costs_test.rs            # 固定の段取り時間・材料消費・発注費と、整数で解く週（MILP）
    ├── setup_carryover_test.rs        # 週をまたぐ段取りの引き継ぎ（全列挙との比較を含む）
    ├── soft_limits_test.rs            # 能力拡張・最低稼働・最大在庫・安全在庫の数量指定（乱数検査を含む）
    ├── demand_priority_test.rs        # 需要区分・遅延・変動幅・費用が原因の欠品（乱数検査を含む）
    ├── logistics_test.rs              # 荷役・輸送手段・配分・処理日数（乱数検査を含む）
    ├── periods_test.rs                # 期間別のリードタイム・生産レート・歩留まり
    ├── cost_tiers_test.rs             # 数量別の単価
    ├── shelf_life_test.rs             # 有効期限
    ├── substitution_test.rs           # 後継品
    ├── partial_planning_test.rs       # 部分計画とデプロイメント
    ├── common/                        # テストの共通処理
    ├── run_control_test.rs            # 実行の記録・ログ・取り消し
    ├── planning_options_test.rs       # コストの重み・制約の切り替え・保管コスト基準・品目別ペナルティ・スレッド数・版数
    ├── scm_fixes_test.rs              # SCM/MRP 修正（輸送フロー配分・誤差の丸め・期末在庫評価・動的調達のPSI）の回帰テスト
    └── parity/                        # パリティ用フィクスチャと生成スクリプト gen_parity.py
```

### 詳細ドキュメントリンク

| ドキュメント | 内容 |
| :--- | :--- |
| [**数理モデル・アルゴリズム解説 (`docs/mathematical_formulation.md`)**](docs/mathematical_formulation.md) | 決定変数、目的関数、在庫収支・BOM・輸送・能力制約の厳密な数式定義、および5段階ポスト処理アルゴリズムの詳細 |
| [**データ辞書・スキーマ定義 (`docs/data_dictionary.md`)**](docs/data_dictionary.md) | 入力マスタ・トランザクション・`config` パラメータおよび出力 JSON の全フィールドの型・デフォルト値・業務上の意味 |
| [**SAP APO SNP との機能比較 (`docs/sap_apo_snp_gap_analysis.md`)**](docs/sap_apo_snp_gap_analysis.md) | SAP APO SNP オプティマイザの50項目との対応状況と、残る不足 |
| [**計算時間の計測 (`docs/performance.md`)**](docs/performance.md) | 規模別・ソルバー別の計算時間、優先順位で解くときの時間、ロットへの丸めの影響、計測プログラムの使い方。 |
| [**高速化の手法と効果 (`docs/speedup_techniques.md`)**](docs/speedup_techniques.md) | 効果のあった手法、効果が無かった手法、残っている案 |
| [**Cloud Run デプロイ・外部連携ガイド (`docs/cloud_run_deployment.md`)**](docs/cloud_run_deployment.md) | Docker ビルド、`gcloud run deploy` コマンド例、IAM 認証、Python クライアントや CLI サブプロセスからの連携実装パターン |

---

## ライセンス (License)

MIT OR Apache-2.0
