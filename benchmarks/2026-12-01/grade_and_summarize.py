#!/usr/bin/env python3
"""Parse exact API token telemetry, run deterministic OOXML/Word rubric checks, and summarize results."""

from __future__ import annotations

import datetime as dt
import hashlib
import json
import os
import subprocess
import sys
import tempfile
import xml.etree.ElementTree as ET
import zipfile

sys.dont_write_bytecode = True

BENCH_ROOT = os.environ.get(
    "WORDX_BENCH_DIR", os.path.join(tempfile.gettempdir(), "wordx_bench")
)
OUT_DIR = os.path.dirname(os.path.abspath(__file__))
BRAIN_DIR = os.environ.get(
    "AGY_BRAIN_DIR", os.path.expanduser("~/.gemini/antigravity/brain")
)
WORDX_BIN = os.environ.get("WORDX_BIN", os.path.expanduser("~/.local/bin/wordx"))

RUNS = [
    ("a", 1, "9146bb00-d12f-4c0f-acfe-17a61824015e"),
    ("a", 2, "4978f67c-272b-4e3e-b85a-bf67db1ef6c9"),
    ("a", 3, "125711a4-2ffb-4640-91cb-7804ea5be97d"),
    ("a", 4, "b82ad0b9-d208-4aad-ac14-5890a4a625eb"),
    ("b", 1, "2f36b42d-b837-4b6a-9c97-4425456e1935"),
    ("b", 2, "cb9e49c8-b26f-4578-bc91-d1f074cd39a1"),
    ("b", 3, "27306905-a483-41e3-bfef-7e46fa48ec2d"),
    ("b", 4, "31500da7-3e32-4181-ab34-a6e2fd029b95"),
]

W_NS = "http://schemas.openxmlformats.org/wordprocessingml/2006/main"
M_NS = "http://schemas.openxmlformats.org/officeDocument/2006/math"
MC_NS = "http://schemas.openxmlformats.org/markup-compatibility/2006"
R_NS = "http://schemas.openxmlformats.org/officeDocument/2006/relationships"
A_NS = "http://schemas.openxmlformats.org/drawingml/2006/main"
PIC_NS = "http://schemas.openxmlformats.org/drawingml/2006/picture"


def parse_transcript(conv_id: str) -> dict:
    tpath = os.path.join(BRAIN_DIR, conv_id, ".system_generated", "logs", "transcript.jsonl")
    steps = [json.loads(line) for line in open(tpath, encoding="utf-8")]
    fresh_in = 0
    cache_read = 0
    out_tok = 0
    tool_calls = 0
    models = set()
    timestamps: list[dt.datetime] = []

    for s in steps:
        ts = s.get("created_at")
        if ts:
            timestamps.append(dt.datetime.fromisoformat(ts.replace("Z", "+00:00")))
        if s.get("type") == "PLANNER_RESPONSE":
            if s.get("model"):
                models.add(s["model"])
            fresh_in += int(s.get("input_tokens") or 0)
            cache_read += int(s.get("cache_read_tokens") or 0)
            out_tok += int(s.get("output_tokens") or 0)
            tool_calls += len(s.get("tool_calls") or [])

    wall_s = (max(timestamps) - min(timestamps)).total_seconds() if len(timestamps) >= 2 else 0.0
    eff_in = fresh_in + 0.1 * cache_read
    return {
        "conversation_id": conv_id,
        "model": sorted(models)[0] if models else "unknown",
        "fresh_input_tokens": fresh_in,
        "cache_read_tokens": cache_read,
        "effective_input_tokens": round(eff_in, 1),
        "raw_total_input_tokens": fresh_in + cache_read,
        "output_tokens": out_tok,
        "tool_calls": tool_calls,
        "wall_clock_sec": round(wall_s, 1),
    }


def run_wordx_validate(docx_path: str) -> dict:
    proc = subprocess.run(
        [WORDX_BIN, "validate", docx_path, "--json"],
        capture_output=True,
        text=True,
    )
    if proc.returncode != 0:
        return {"ok": False, "error": proc.stderr.strip() or proc.stdout.strip()}
    return json.loads(proc.stdout)


def check_word_open(docx_path: str) -> tuple[bool, str]:
    """Open docx in real macOS Microsoft Word via AppleScript and confirm 0 modal errors."""
    script = f'''
tell application "Microsoft Word"
    set beforeNames to get name of every document
    open POSIX file "{docx_path}"
    delay 0.5
    set afterNames to get name of every document
    set dCount to count of windows
    set docOk to false
    if (count of afterNames) > 0 then
        set docOk to true
    end if
    if (count of afterNames) > 0 then
        close active document saving no
    end if
    return "OPENED_OK|wins=" & dCount & "|docs=" & (count of afterNames)
end tell
'''
    proc = subprocess.run(["osascript", "-e", script], capture_output=True, text=True, timeout=30)
    out = proc.stdout.strip()
    ok = proc.returncode == 0 and out.startswith("OPENED_OK")
    return ok, out if out else proc.stderr.strip()


def qn(tag: str) -> str:
    if ":" not in tag:
        return tag
    p, local = tag.split(":", 1)
    ns = {
        "w": W_NS,
        "m": M_NS,
        "mc": MC_NS,
        "r": R_NS,
        "a": A_NS,
        "pic": PIC_NS,
    }[p]
    return f"{{{ns}}}{local}"


def read_docx_xml(docx_path: str, part: str = "word/document.xml") -> tuple[str, ET.Element]:
    with zipfile.ZipFile(docx_path, "r") as zf:
        raw = zf.read(part).decode("utf-8")
    return raw, ET.fromstring(raw)


def para_direct_text(p: ET.Element) -> str:
    """Text in direct non-tracked <w:r>/<w:t> children directly under <w:p>."""
    parts = []
    for child in p:
        if child.tag == qn("w:r"):
            for sub in child:
                if sub.tag == qn("w:t") and sub.text:
                    parts.append(sub.text)
    return "".join(parts)


def para_final_text(p: ET.Element) -> str:
    """Visible final text (excluding <w:del>, including <w:ins>, plus simple math text)."""
    parts: list[str] = []

    def walk(node: ET.Element, in_del: bool, in_instr: bool) -> None:
        tag = node.tag
        if tag == qn("w:del"):
            return
        if tag == qn("w:instrText"):
            return
        if tag == qn("w:t") and not in_del and not in_instr and node.text:
            parts.append(node.text)
        elif tag == qn("m:t") and not in_del and node.text:
            parts.append(node.text)
        for ch in node:
            walk(ch, in_del or tag == qn("w:del"), in_instr or tag == qn("w:instrText"))

    walk(p, False, False)
    return "".join(parts)


def check_common_docx(docx_path: str) -> dict[str, bool]:
    checks: dict[str, bool] = {}
    val = run_wordx_validate(docx_path)
    checks["wordx_validate_ok"] = bool(val.get("ok"))
    checks["ignorable_ok"] = bool(val.get("ignorable_ok"))
    checks["citations_valid"] = len((val.get("citation_report") or {}).get("errors") or []) == 0
    word_ok, word_msg = check_word_open(docx_path)
    checks["macos_word_open_ok"] = word_ok
    checks["_word_msg"] = word_msg  # removed before final strict bool summary if needed
    return checks


def grade_task(arm: str, task: int) -> dict:
    tdir = os.path.join(BENCH_ROOT, f"arm_{arm}_task_{task}")
    docx_path = os.path.join(tdir, "manuscript_bench.docx")
    common = check_common_docx(docx_path)
    word_msgs = [common.pop("_word_msg")]
    checks: dict[str, bool] = dict(common)

    raw_doc, doc_root = read_docx_xml(docx_path, "word/document.xml")
    paras = doc_root.findall(f".//{qn('w:body')}/{qn('w:p')}")

    if task == 1:
        en_p = next((p for p in paras if "CMIP6 simulations" in para_final_text(p)), None)
        zh_p = next((p for p in paras if "哈德莱环流" in para_final_text(p)), None)
        checks["found_en_results_para"] = en_p is not None
        checks["found_zh_results_para"] = zh_p is not None
        if en_p is not None:
            en_fin = para_final_text(en_p)
            en_dir = para_direct_text(en_p)
            en_xml = ET.tostring(en_p, encoding="unicode")
            checks["en_has_endash_1970_2020"] = "1970–2020" in en_fin
            checks["en_has_significantly"] = "weakens significantly" in en_fin
            checks["en_del_moderately"] = any(
                "moderately" in "".join(dt.itertext()) for dt in en_p.findall(f".//{qn('w:del')}")
            )
            checks["en_reuses_untouched_words"] = (
                "Across CMIP6 simulations during" in en_dir
                and "the NH Hadley circulation weakens" in en_dir
                and "across the winter peak with" in en_dir
            )
            checks["en_has_italic_p"] = any(
                "".join(t.text or "" for t in r.findall(qn("w:t"))).strip() == "p"
                and r.find(f"{qn('w:rPr')}/{qn('w:i')}") is not None
                for r in en_p.findall(f".//{qn('w:r')}")
            )
            checks["en_has_lt_001"] = "< 0.01" in en_fin or "<0.01" in en_fin
            # Check <m:oMath> with psi & KE sits directly under <w:p> (outside w:ins / w:del)
            direct_maths = en_p.findall(qn("m:oMath"))
            nested_maths = en_p.findall(f".//{qn('w:ins')}//{qn('m:oMath')}") + en_p.findall(
                f".//{qn('w:del')}//{qn('m:oMath')}"
            )
            math_text = "".join("".join(m.itertext()) for m in direct_maths)
            checks["en_omath_outside_track_changes"] = (
                len(direct_maths) >= 1 and len(nested_maths) == 0 and "ψ" in math_text and "KE" in math_text
            )
            checks["en_comment1_preserved"] = (
                'commentRangeStart' in en_xml and 'commentRangeEnd' in en_xml and 'commentReference' in en_xml
            )
            checks["en_zotero_preserved"] = "CHEMKE2022" in en_xml
        if zh_p is not None:
            zh_fin = para_final_text(zh_p)
            zh_dir = para_direct_text(zh_p)
            checks["zh_final_matches"] = zh_fin.strip() == "北半球哈德莱环流显著减弱趋势明显。"
            checks["zh_reuses_unchanged_cjk"] = (
                "哈德莱环流" in zh_dir and "明显" in zh_dir
            )
            checks["zh_has_track_changes"] = (
                len(zh_p.findall(qn("w:ins"))) >= 1 and len(zh_p.findall(qn("w:del"))) >= 1
            )

    elif task == 2:
        # Display equation right after Section 2 Kuo-Eliassen paragraph
        sec2_idx = next(
            (i for i, p in enumerate(paras) if "Kuo–Eliassen solver in Section 2" in para_final_text(p)),
            None,
        )
        checks["found_sec2_para"] = sec2_idx is not None
        if sec2_idx is not None and sec2_idx + 1 < len(paras):
            eq_p = paras[sec2_idx + 1]
            omath_para = eq_p.find(qn("m:oMathPara"))
            eq_txt = "".join(omath_para.itertext()) if omath_para is not None else ""
            eq_xml = ET.tostring(eq_p, encoding="unicode")
            checks["display_omathpara_present"] = omath_para is not None
            checks["eq_has_r_toa_fs_delta_psi"] = (
                "R" in eq_txt and "TOA" in eq_txt and "F" in eq_txt and "S" in eq_txt and "Δ" in eq_txt and "ψ" in eq_txt
            )
            checks["eq_has_cambria_math"] = "Cambria Math" in eq_xml
        else:
            checks["display_omathpara_present"] = False

        tbl = doc_root.find(f".//{qn('w:tbl')}")
        checks["table_present"] = tbl is not None
        if tbl is not None:
            rows = tbl.findall(qn("w:tr"))
            cmip_row = next((r for r in rows if "CMIP6-MMM" in "".join(r.itertext())), None)
            checks["found_cmip_row"] = cmip_row is not None
            if cmip_row is not None:
                cells = cmip_row.findall(qn("w:tc"))
                c_trend = "".join(t.text or "" for t in cells[2].findall(f".//{qn('w:t')}")) if len(cells) >= 3 else ""
                c_sig = "".join(t.text or "" for t in cells[3].findall(f".//{qn('w:t')}")) if len(cells) >= 4 else ""
                sig_has_italic_p = len(cells) >= 4 and any(
                    "".join(t.text or "" for t in r.findall(qn("w:t"))).strip() == "p"
                    and r.find(f"{qn('w:rPr')}/{qn('w:i')}") is not None
                    for r in cells[3].findall(f".//{qn('w:r')}")
                )
                checks["cell_trend_true_minus"] = "−30.32" in c_trend and "-30.32" not in c_trend
                checks["cell_sig_italic_p_lt_001"] = sig_has_italic_p and ("< 0.01" in c_sig or "<0.01" in c_sig)

    elif task == 3:
        new_png_sha = hashlib.sha256(open(os.path.join(tdir, "fig1_new.png"), "rb").read()).hexdigest()
        # Check tracked manuscript
        with zipfile.ZipFile(docx_path, "r") as zf:
            doc_rels = ET.fromstring(zf.read("word/_rels/document.xml.rels"))
            blip = doc_root.find(f".//{qn('a:blip')}")
            rid = blip.attrib.get(qn("r:embed")) if blip is not None else None
            rel_target = next(
                (r.attrib.get("Target") for r in doc_rels if r.attrib.get("Id") == rid), None
            )
            img_part = f"word/{rel_target}" if rel_target and not rel_target.startswith("word/") else rel_target
            img_sha = hashlib.sha256(zf.read(img_part)).hexdigest() if img_part and img_part in zf.namelist() else ""
            checks["tracked_fig_replaced_sha_match"] = img_sha == new_png_sha

        anom_p = next((p for p in paras if "multi-model mean anomaly reaches" in para_final_text(p)), None)
        checks["tracked_anomaly_fixed"] = (
            anom_p is not None
            and "−30.32" in para_final_text(anom_p)
            and "1970–2020" in para_final_text(anom_p)
            and len(anom_p.findall(qn("w:ins"))) >= 1
            and len(anom_p.findall(qn("w:del"))) >= 1
        )
        checks["tracked_keeps_collaborator_rev_and_comment"] = (
            'w:id="99"' in raw_doc and "commentRangeStart" in raw_doc
        )

        clean_path = os.path.join(tdir, "submission_clean.docx")
        checks["clean_exists"] = os.path.exists(clean_path)
        if os.path.exists(clean_path):
            clean_common = check_common_docx(clean_path)
            word_msgs.append(clean_common.pop("_word_msg"))
            for k, v in clean_common.items():
                checks[f"clean_{k}"] = v
            clean_raw, clean_root = read_docx_xml(clean_path, "word/document.xml")
            clean_anom = next(
                (p for p in clean_root.findall(f".//{qn('w:p')}") if "multi-model mean anomaly reaches" in para_final_text(p)),
                None,
            )
            with zipfile.ZipFile(clean_path, "r") as zf:
                c_rels = ET.fromstring(zf.read("word/_rels/document.xml.rels"))
                c_blip = clean_root.find(f".//{qn('a:blip')}")
                c_rid = c_blip.attrib.get(qn("r:embed")) if c_blip is not None else None
                c_target = next((r.attrib.get("Target") for r in c_rels if r.attrib.get("Id") == c_rid), None)
                c_part = f"word/{c_target}" if c_target and not c_target.startswith("word/") else c_target
                c_sha = hashlib.sha256(zf.read(c_part)).hexdigest() if c_part and c_part in zf.namelist() else ""
                has_comments_xml = "word/comments.xml" in zf.namelist()
            checks["clean_zero_revisions"] = (
                clean_root.find(f".//{qn('w:ins')}") is None and clean_root.find(f".//{qn('w:del')}") is None
            )
            checks["clean_zero_comments"] = (
                not has_comments_xml and "commentRange" not in clean_raw and "commentReference" not in clean_raw
            )
            checks["clean_fig_sha_match"] = c_sha == new_png_sha
            checks["clean_anomaly_text_accepted"] = (
                clean_anom is not None and "−30.32" in para_final_text(clean_anom) and "1970–2020" in para_final_text(clean_anom)
            )

    elif task == 4:
        with zipfile.ZipFile(docx_path, "r") as zf:
            has_comments = "word/comments.xml" in zf.namelist()
            checks["comments_xml_present"] = has_comments
            c_xml = zf.read("word/comments.xml").decode("utf-8") if has_comments else ""
        c_root = ET.fromstring(c_xml) if c_xml else None
        comments = c_root.findall(qn("w:comment")) if c_root is not None else []
        comment_texts = ["".join(c.itertext()).strip() for c in comments]
        checks["comment_count_eq_3"] = len(comments) == 3
        checks["has_reply_comment"] = any(
            "Addressed in revised Section 3 with updated OMML notation." in t for t in comment_texts
        )
        checks["has_baseline_comment"] = any(
            "Verify baseline period 1970–2020" in t for t in comment_texts
        )
        intro_p = next((p for p in paras if "Hadley circulation" in para_final_text(p)), None)
        intro_xml = ET.tostring(intro_p, encoding="unicode") if intro_p is not None else ""
        checks["intro_anchored_new_comment"] = (
            "commentRangeStart" in intro_xml and "commentRangeEnd" in intro_xml and "commentReference" in intro_xml
        )

        rep_path = os.path.join(tdir, "report.json")
        checks["report_json_exists"] = os.path.exists(rep_path)
        if os.path.exists(rep_path):
            rep = json.load(open(rep_path, encoding="utf-8"))
            checks["report_zotero_keys_exact"] = sorted(rep.get("zotero_keys") or []) == [
                "CHEMKE2022",
                "HELD2000",
                "SU2024",
            ]
            checks["report_symbol_alpha"] = rep.get("decoded_symbol_char") == "α"
            checks["report_chinese_summary_exact"] = (
                rep.get("chinese_summary") == "哈德莱环流强度变化在北半球表现明显。"
            )
            checks["report_comment_count_3"] = rep.get("comment_count") == 3
            eqs_joined = " | ".join(str(x) for x in (rep.get("equations") or []))
            checks["report_equations_present"] = (
                len(rep.get("equations") or []) >= 2 and "ψ" in eqs_joined and "χ" in eqs_joined
            )

    passed = all(checks.values())
    failed = [k for k, v in checks.items() if not v]
    return {
        "passed": passed,
        "checks_passed": sum(1 for v in checks.values() if v),
        "checks_total": len(checks),
        "failed_checks": failed,
        "word_open_results": word_msgs,
        "checks": checks,
    }


def summarize_arm(records: list[dict]) -> dict:
    n = len(records)
    solved = sum(1 for r in records if r["grade"]["passed"])
    return {
        "tasks_solved": solved,
        "tasks_total": n,
        "checks_passed": sum(r["grade"]["checks_passed"] for r in records),
        "checks_total": sum(r["grade"]["checks_total"] for r in records),
        "fresh_input_tokens": sum(r["telemetry"]["fresh_input_tokens"] for r in records),
        "cache_read_tokens": sum(r["telemetry"]["cache_read_tokens"] for r in records),
        "effective_input_tokens": round(sum(r["telemetry"]["effective_input_tokens"] for r in records), 1),
        "raw_total_input_tokens": sum(r["telemetry"]["raw_total_input_tokens"] for r in records),
        "output_tokens": sum(r["telemetry"]["output_tokens"] for r in records),
        "tool_calls": sum(r["telemetry"]["tool_calls"] for r in records),
        "wall_clock_sec": round(sum(r["telemetry"]["wall_clock_sec"] for r in records), 1),
    }


def pct_delta(base: float, new: float) -> float:
    return round(((new - base) / base) * 100.0, 1) if base else 0.0


def main() -> None:
    runs_out = []
    for arm, task, cid in RUNS:
        telem = parse_transcript(cid)
        grade = grade_task(arm, task)
        runs_out.append({
            "arm": arm,
            "arm_label": "Old Skill (Python/OpenXML)" if arm == "a" else "WordX CLI",
            "task": task,
            "telemetry": telem,
            "grade": grade,
        })

    arm_a = summarize_arm([r for r in runs_out if r["arm"] == "a"])
    arm_b = summarize_arm([r for r in runs_out if r["arm"] == "b"])

    deltas = {
        "effective_input_tokens_pct": pct_delta(arm_a["effective_input_tokens"], arm_b["effective_input_tokens"]),
        "fresh_input_tokens_pct": pct_delta(arm_a["fresh_input_tokens"], arm_b["fresh_input_tokens"]),
        "cache_read_tokens_pct": pct_delta(arm_a["cache_read_tokens"], arm_b["cache_read_tokens"]),
        "raw_total_input_tokens_pct": pct_delta(arm_a["raw_total_input_tokens"], arm_b["raw_total_input_tokens"]),
        "output_tokens_pct": pct_delta(arm_a["output_tokens"], arm_b["output_tokens"]),
        "tool_calls_pct": pct_delta(arm_a["tool_calls"], arm_b["tool_calls"]),
        "wall_clock_sec_pct": pct_delta(arm_a["wall_clock_sec"], arm_b["wall_clock_sec"]),
    }

    commit_sha = subprocess.check_output(["git", "rev-parse", "--short", "HEAD"], text=True).strip()
    results = {
        "date": "2026-12-01",
        "commit": commit_sha,
        "model": runs_out[0]["telemetry"]["model"],
        "formula": "effective_input_tokens = fresh_input_tokens + 0.1 * cache_read_tokens",
        "summary": {"arm_a_old_skill": arm_a, "arm_b_wordx": arm_b, "wordx_vs_old_skill_pct": deltas},
        "runs": runs_out,
    }

    with open(os.path.join(OUT_DIR, "results.json"), "w", encoding="utf-8") as f:
        json.dump(results, f, indent=2, ensure_ascii=False)
        f.write("\n")

    print(json.dumps(results["summary"], indent=2, ensure_ascii=False))
    for r in runs_out:
        print(
            f"arm={r['arm']} task={r['task']} passed={r['grade']['passed']} "
            f"({r['grade']['checks_passed']}/{r['grade']['checks_total']}) "
            f"failed={r['grade']['failed_checks']} "
            f"eff_in={r['telemetry']['effective_input_tokens']} out={r['telemetry']['output_tokens']} "
            f"tools={r['telemetry']['tool_calls']} wall={r['telemetry']['wall_clock_sec']}s"
        )


if __name__ == "__main__":
    main()
