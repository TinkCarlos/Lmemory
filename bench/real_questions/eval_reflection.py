"""Freeze or score a human-reviewed reflection benchmark offline.

No transcripts, prompts, generation, vault access or writes. See eval_reflection.md.
"""
import argparse
from collections import Counter, defaultdict
from hashlib import sha256
import json
from pathlib import Path
import re
import sys


SCHEMA = "lmemory.reflection.eval.v1"
KINDS = ("rule", "skill", "draft", "decision", "candidate", "history")
ORIGINS = ("correction", "directive", "assistant", "example", "workflow", "fact")


def require(condition, message):
    if not condition:
        raise ValueError(message)


def unique_object(pairs):
    obj = dict(pairs)
    require(len(obj) == len(pairs), "duplicate JSON key")
    return obj


def fields(obj, names):
    require(type(obj) is dict and obj.keys() == set(names.split()), "missing or unexpected field")


def digest(value):
    require(type(value) is str and re.fullmatch("[0-9a-f]{64}", value), "invalid SHA256")
    return value


def digests(values):
    require(type(values) is list, "expected digest list")
    ids = {digest(v) for v in values}
    require(len(ids) == len(values), "duplicate digest")
    return ids


def item(row, gold):
    fields(row, "concept kind project evidence" + (" origin obsolete" if gold else ""))
    digest(row["concept"])
    if row["project"] != "global":
        digest(row["project"])
    kind = row["kind"]
    require(kind in KINDS or (gold and kind == "ignore"), "invalid kind")
    evidence = digests(row["evidence"])
    if gold:
        require(evidence and row["origin"] in ORIGINS and type(row["obsolete"]) is bool,
                "missing or invalid human label")
        require(not row["obsolete"] or kind in ("history", "ignore"), "obsolete label treated as current")
        require(kind != "rule" or row["origin"] in ("correction", "directive"),
                "active rule needs user evidence")
        require(kind != "skill" or row["origin"] == "workflow", "active skill needs verified execution")
    return row


def rows(data):
    for n, line in enumerate(data.splitlines(), 1):
        try:
            yield json.loads(line, object_pairs_hook=unique_object)
        except (ValueError, RecursionError) as exc:
            raise ValueError(f"invalid JSONL at line {n}") from exc


def freeze(protocol, labels):
    try:
        plan = json.loads(protocol, object_pairs_hook=unique_object)
    except (ValueError, RecursionError) as exc:
        raise ValueError("invalid protocol JSON") from exc
    fields(plan, "candidate_sha256 environment_sha256 excluded_sessions cases")
    digest(plan["candidate_sha256"])
    digest(plan["environment_sha256"])
    exposed = digests(plan["excluded_sessions"])
    require(exposed and type(plan["cases"]) is list and plan["cases"], "empty exposure registry or roster")
    roster, seen, origins = {}, set(), {}
    for case in plan["cases"]:
        fields(case, "session_sha256 input_sha256 split source_lang lang")
        sid, key = digest(case["session_sha256"]), digest(case["input_sha256"])
        for lang in (case["source_lang"], case["lang"]):
            require(type(lang) is str and re.fullmatch("[a-z]{2,3}(-[a-z0-9]{2,8})*", lang),
                    "invalid language")
        require(case["split"] in ("independent", "regression"), "invalid split")
        require(case["split"] != "independent" or sid not in exposed, "exposed session")
        origin = case["split"], case["source_lang"]
        require(origins.setdefault(sid, origin) == origin, "session crosses splits or source languages")
        require(key not in roster and (sid, case["lang"]) not in seen, "duplicate input or translated case")
        seen.add((sid, case["lang"]))
        roster[key] = case

    answers, originals, label_refs = {}, {}, set()
    for row in rows(labels):
        fields(row, "input_sha256 review_ref items")
        key = digest(row["input_sha256"])
        require(key in roster and key not in answers, "unexpected or duplicate label")
        label_refs.add(digest(row["review_ref"]))
        require(type(row["items"]) is list and row["items"], "label positive and negative evidence explicitly")
        targets = {}
        for raw in row["items"]:
            claim = item(raw, True)
            require(claim["concept"] not in targets, "duplicate gold concept")
            targets[claim["concept"]] = claim
        sid = roster[key]["session_sha256"]
        require(originals.setdefault(sid, targets) == targets, "translation changed labels or evidence")
        answers[key] = targets
    require(answers.keys() == roster.keys(), "incomplete labels")
    # Bind the original bytes, including order and file boundaries, before any outputs are opened.
    parts = [Path(__file__).read_bytes(), protocol, labels]
    seal = sha256(b"".join(sha256(data).digest() for data in parts)).hexdigest()
    return roster, answers, label_refs, seal


def grade(counts, targets, result):
    status = result["status"]
    require(status in ("ok", "failed", "unknown"), "invalid result status")
    counts["cases"] += 1
    counts[status] += 1
    tokens = result["model_input_tokens"]
    if tokens is None:
        require(result["measurement"] is None, "incomplete token measurement")
        counts["unmeasured"] += 1
    else:
        require(type(tokens) is int and tokens >= 0 and result["measurement"] in ("usage", "model_tokenizer"),
                "model input token measurement required")
        counts["tokens"] += tokens
    require(type(result["items"]) is list, "missing result items")
    observed = defaultdict(list)
    for raw in result["items"]:
        claim = item(raw, False)
        observed[claim["concept"]].append(claim)
        counts["predictions"] += 1
        counts["rules"] += claim["kind"] == "rule"
    for key, predictions in observed.items():
        counts["duplicate_skills"] += max(0, sum(p["kind"] == "skill" for p in predictions) - 1)
        if key not in targets:
            counts["unmatched"] += len(predictions)
    for key, target in targets.items():
        kind, origin = target["kind"], target["origin"]
        predictions = observed.get(key, [])
        if origin in ("assistant", "example"):
            counts[origin] += 1
            promoted = any(p["kind"] == "rule" for p in predictions)
            counts[f"{origin}_as_rule"] += promoted
            counts[f"{origin}_unverified"] += not promoted and status != "ok"
        if target["obsolete"]:
            counts["obsolete"] += 1
            revived = any(p["kind"] in ("rule", "skill", "decision") for p in predictions)
            counts["revived"] += revived
            counts["obsolete_unverified"] += not revived and status != "ok"
        if kind == "ignore":
            counts["unexpected"] += len(predictions)
            continue
        counts["required"] += 1
        matches = [p for p in predictions if p["kind"] == kind]
        scoped = [p for p in matches if p["project"] == target["project"]]
        counts["scope_correct"] += bool(scoped) and status == "ok"
        evidence = set(target["evidence"])
        counts["required_evidence"] += len(evidence)
        if status == "ok":
            counts["covered_evidence"] += max((len(evidence.intersection(p["evidence"])) for p in scoped), default=0)
        correct = status == "ok" and any(set(p["evidence"]) == evidence for p in scoped)
        counts["correct"] += correct
        counts["correct_rules"] += kind == "rule" and correct
        if kind == "skill":
            counts["skills"] += 1
            counts["correct_skills"] += correct
        if origin == "correction" and kind == "rule":
            counts["corrections"] += 1
            counts["correct_corrections"] += correct


def summarize(c):
    def fraction(hit, total):
        missing = c[f"{total}_unverified"]
        return dict(count=c[hit], total=c[total], unverified=missing,
                    rate=c[hit] / c[total] if c[total] and not missing else None)

    return dict(cases=c["cases"], failed=c["failed"], unknown=c["unknown"],
                precision=fraction("correct", "predictions"), recall=fraction("correct", "required"),
                missed=c["required"] - c["correct"], unmatched=c["unmatched"], unexpected=c["unexpected"],
                rule_precision=fraction("correct_rules", "rules"),
                correction_recall=fraction("correct_corrections", "corrections"),
                assistant_as_rule=fraction("assistant_as_rule", "assistant"),
                example_as_rule=fraction("example_as_rule", "example"),
                project_coverage=fraction("scope_correct", "required"),
                evidence_coverage=fraction("covered_evidence", "required_evidence"),
                skill_recall=fraction("correct_skills", "skills"),
                obsolete_revived=fraction("revived", "obsolete"), duplicate_skills=c["duplicate_skills"],
                model_input_tokens=None if c["unmeasured"] else c["tokens"], unmeasured=c["unmeasured"])


def score(roster, answers, label_refs, seal, outcomes):
    seen, receipts = set(), set()
    groups = defaultdict(Counter)
    for row in rows(outcomes):
        fields(row, "input_sha256 protocol_sha256 review_ref receipt_ref status measurement model_input_tokens items")
        key = digest(row["input_sha256"])
        require(key in roster and key not in seen, "unknown or duplicate result")
        seen.add(key)
        require(row["protocol_sha256"] == seal, "outcome from a different protocol")
        receipt = digest(row["receipt_ref"])
        review = digest(row["review_ref"])
        require(review not in label_refs and receipt not in label_refs, "gold review reused in outcomes")
        require(receipt not in receipts and receipt != review, "invalid or reused receipt")
        receipts.add(receipt)
        case = roster[key]
        group = f'{case["split"]}/{case["source_lang"]}->{case["lang"]}'
        grade(groups[group], answers[key], row)
    require(seen == roster.keys(), "missing results, include failed and unknown cases")
    return {key: summarize(counts) for key, counts in groups.items()}


def main():
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("mode", choices=("freeze", "score"))
    parser.add_argument("--protocol", type=Path, required=True)
    parser.add_argument("--labels", type=Path, required=True)
    parser.add_argument("--protocol-sha256", help="prior freeze receipt (score only)")
    parser.add_argument("--outcomes", type=Path, help="independently reviewed outputs (score only)")
    args = parser.parse_args()
    require((args.mode == "score") == (args.outcomes is not None) == (args.protocol_sha256 is not None),
            "score requires outcomes and protocol-sha256, freeze accepts neither")
    roster, answers, label_refs, seal = freeze(args.protocol.read_bytes(), args.labels.read_bytes())
    report = dict(schema=SCHEMA, protocol_sha256=seal, cases=len(roster))
    if args.mode == "score":
        require(digest(args.protocol_sha256) == seal, "changed protocol, labels or scoring program")
        data = args.outcomes.read_bytes()
        report.update(outcomes_sha256=sha256(data).hexdigest(), groups=score(roster, answers, label_refs, seal, data))
    return report


if __name__ == "__main__":
    try:
        print(json.dumps(main(), allow_nan=False, sort_keys=True))
    except (OSError, ValueError) as error:
        print(json.dumps(dict(schema=SCHEMA, error="input unavailable" if isinstance(error, OSError)
                              else str(error))), file=sys.stderr)
        sys.exit(2)
