# Controlled Benchmark: Legacy OpenXML Skill vs `WordX` CLI (`2026-12-01`)

Head-to-head controlled evaluation comparing the legacy Python/OpenXML workflow skill (`word-manuscript-automation/SKILL.md`, 26,820 bytes) against `WordX` (`wordx 0.1.0` at commit `d87f81f`, `skills/wordx/SKILL.md`, 6,091 bytes) across four bilingual (English + Chinese) academic `.docx` editing tasks.

## Experimental Setup

- **Model**: `gemini-4-hydrogen-high` (8 strictly isolated fresh subagents — zero shared conversation history).
- **Fixture** ([`generate_fixture.py`](generate_fixture.py)): Identical ~25-paragraph numerical-solver manuscript (`manuscript_bench.docx`) containing 4 Zotero `ADDIN ZOTERO_ITEM CSL_CITATION` fields, native `<m:oMath>` equations (`Cambria Math`), pre-existing collaborator `<w:ins>` revisions, reviewer comment `#1` (`<w:commentRangeStart>`/`<w:commentRangeEnd>`), a legacy `<w:sym w:font="Symbol" w:char="F061"/>` (`α`), `<w:noBreakHyphen/>`, a 3×4 scientific data table, and an embedded DrawingML PNG (`fig1_old.png`).
- **Tasks** (identical prompts across both arms, no Word GUI opened during timed agent execution):
  1. **Task 1 (`word-reuse`)**: Tracked word-level revision (`author="Author A"`) on English Results (en-dash `2020–2025`, `converges steadily` → `converges rapidly` reusing unchanged words, italic *p* `< 0.01`, inline `<m:oMath>` $\alpha_k$ outside `<w:ins>`, Zotero `[1]` & comment #1 intact) + Chinese revision (`高温条件下实验样本处理流程显著优化稳定。` reusing `实验样本处理流程` & `稳定`).
  2. **Task 2 (`math-table`)**: Insert display `<m:oMathPara>` ($E_{\mathrm{tot}} = F_T + \Delta \alpha$, Cambria Math) + update `Solver-MMM` table cells (`−1.42` U+2212, italic *p* `< 0.01`).
  3. **Task 3 (`figure-clean`)**: Replace embedded Figure 1 PNG (`fig1_new.png`), apply tracked minus/en-dash fixes, and export `submission_clean.docx` (0 `<w:ins>`/`<w:del>`, 0 comments) without modifying tracked `manuscript_bench.docx`.
  4. **Task 4 (`read-comments`)**: Read full bilingual manuscript (incl. Symbol-font `α` & OMML), reply to comment #1, add anchored comment on `"adaptive numerical solver"`, and emit structured `report.json`.
- **Grading** ([`grade_and_summarize.py`](grade_and_summarize.py)): 61 deterministic OOXML/Zotero/content assertions + `wordx validate` + real macOS **Microsoft Word** open check (`OPENED_OK`, 0 repair dialogs) on all 10 output `.docx` files.
- **Telemetry**: Extracted directly from each isolated run's API response log (`transcript.jsonl`). Effective input uses the standard prompt-cache weighting `fresh_input + 0.1 × cache_read`.

> *Sample manuscript prose and synthetic citation keys shown here were anonymized to generic numerical-solver text after benchmark execution; all token counts, pass/fail scores, and timings remain verbatim from the 8-run controlled experiment.*

## Aggregate Results

| Metric | Legacy OpenXML Skill | `WordX` CLI (`0.1.0`) | Delta (`WordX` vs Legacy) |
| :--- | ---: | ---: | ---: |
| **Tasks solved** | **4 / 4** | **4 / 4** | Equal (`100%`) |
| **Deterministic checks passed** | **61 / 61** | **61 / 61** | Equal (`100%`) |
| **macOS Microsoft Word clean open** | **5 / 5 files** | **5 / 5 files** | Equal (`0 dialogs`) |
| **Output tokens** | `71,975` | **`33,086`** | **`−54.0%` (`2.18×` fewer)** |
| **Fresh (uncached) input tokens** | `306,117` | **`272,686`** | **`−10.9%`** |
| **Cache-read input tokens** | **`1,665,787`** | `1,948,761` | `+17.0%` |
| **Effective input tokens** (`fresh + 0.1×cache`) | `472,695.7` | **`467,562.1`** | **`−1.1%`** |
| **Raw total input tokens** | **`1,971,904`** | `2,221,447` | `+12.7%` |
| **Tool calls** | **`38`** | `82` | `+115.8%` |
| **Total wall-clock time** | `441.0 s` | **`408.0 s`** | **`−7.5%` (`33.0 s` faster)** |

## Per-Task Breakdown

| Task | Legacy Skill (`eff_in` / `out` / `tools` / `wall`) | `WordX` CLI (`eff_in` / `out` / `tools` / `wall`) | Output Token Savings | Checks |
| :--- | :--- | :--- | ---: | :---: |
| **1. Word-Reuse Revision** | `113,719.3` / `18,124` / `8` / `101.0 s` | `122,575.4` / **`8,447`** / `15` / **`90.0 s`** | **`−53.4%`** | `18/18` vs `18/18` |
| **2. Display OMML + Table** | `124,540.6` / `23,344` / `10` / `150.0 s` | **`114,963.3`** / **`8,714`** / `20` / **`94.0 s`** | **`−62.7%`** | `12/12` vs `12/12` |
| **3. Figure + Clean Export** | `112,263.2` / `15,029` / `10` / `94.0 s` | `112,768.7` / **`8,346`** / `25` / `98.0 s` | **`−44.5%`** | `16/16` vs `16/16` |
| **4. Read + Comments + JSON** | `122,172.6` / `15,478` / `10` / `96.0 s` | **`117,254.7`** / **`7,579`** / `22` / `126.0 s` | **`−51.0%`** | `15/15` vs `15/15` |

Raw machine-readable data: [`results.json`](results.json).

## Honest Caveats & Engineering Takeaways

1. **Where `WordX` wins decisively**: Output tokens drop by **`54.0%`** (`71,975 → 33,086`) and fresh uncached input drops by **`10.9%`**, because the agent issues declarative CLI operations instead of authoring large one-off Python/OpenXML string-patching and OMML-generation scripts.
2. **Why cache-read input and tool calls were higher (`+17.0%` / `82` vs `38`)**: In CLI mode on an unfamiliar environment, the agent issued separate `--help` inspections and sequential single-subcommand calls (`inspect`, `read`, `edit`, `edit`, `validate`), accumulating more conversation turns than a monolithic Python script. Using `wordx batch` / `wordx_batch` or `wordx mcp` collapses those multi-step CLI round-trips.
3. **Single-trial scope**: This benchmark runs `N = 1` isolated trial per task on one frontier model (`gemini-4-hydrogen-high`), where both approaches achieved `4/4` (`61/61` checks). The correctness margin of deterministic byte-span patching typically widens on smaller models or multi-hundred-paragraph manuscripts with complex Zotero/EndNote fields.

## Reproduce Locally (Zero Internal-Disk Scratch)

```sh
export TMPDIR=/path/to/external-scratch/tmp
export WORDX_BENCH_DIR=/path/to/external-scratch/bench
export PYTHONDONTWRITEBYTECODE=1
python3 -B benchmarks/2026-12-01/generate_fixture.py
```
