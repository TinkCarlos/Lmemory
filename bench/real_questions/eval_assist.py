"""Score already reviewed real tasks. No retrieval, model calls, writes or raw text.

Run with --spec for the contract. Freeze --protocol before collecting outcomes.
Keep its protocol_sha256 with the approval, then pass the same --protocol together
with --protocol-sha256 and --tasks. The caller verifies local approvals, underlying
receipts and completeness of the export. Digests bind records, they do not grant
permission. Neither the script nor its report can enable a policy.
"""
import argparse
from collections import Counter, defaultdict
from datetime import datetime, timezone
from hashlib import sha256
import json
import math
from pathlib import Path
import re
import statistics
import sys


SCHEMA = "lmemory.assist.eval.v1"
ARMS = ("baseline", "candidate")
CHANGES = ("tighten_scope", "prefer_verified", "limit_repeats")
CRITICAL = ("rule_loss", "privacy_leak", "unauthorized", "withdrawn", "cancelled", "source_corruption")
HINTS = ("useful", "wrong", "duplicate", "irrelevant", "unknown")
RATES = ("repeat", "accuracy", "disturbance", "coverage", "first_pass", "hint_coverage", "unknown")
COSTS = ("end_ms", "output_tokens", "model_input_tokens", "optional_tokens", "extra_model_calls")
PROTOCOL = ("mode project_key baseline_version candidate_version change frozen_at window_start window_end "
            "approval_ref experiment_ref environment_ref independent excluded_sessions min_sessions "
            "time_budget_ms output_budget_tokens").split()
TASK = ("protocol_sha256 project_key task_id session_id host_id review_ref requested_at evidence_cutoff "
        "should_silence needs required_evidence results").split()
RESULT = "version context_sha256 receipt_ref hints covered evidence first_pass critical".split() + list(COSTS)
RULES = dict(primary="repeat", min_relative_reduction=.20, min_accuracy=.90, max_disturbance=.02,
             min_coverage_gain_exclusive=0, min_first_pass_gain=0, max_optional_tokens=160,
             max_extra_model_calls=0, stop_on=["critical_errors", "evidence_losses"],
             ci="95% delete-one-source-session jackknife, normal approximation. "
                "At 0 or 1, absolute rates use a conservative independent-session bound.",
             confidence_gate="lower bound >= 0 on repeat reduction, coverage and first-pass gains",
             zero_baseline="candidate repeat must remain zero, coverage must improve")


def spec():
    return dict(schema=SCHEMA, rules=RULES, protocol=PROTOCOL, task=TASK, result=RESULT,
                extra_result_field={"offline": "omission", "shadow": "omission", "trial": "repeat"},
                changes=CHANGES, critical=CRITICAL, hints=HINTS, rates=RATES, notes=[
        "One approved JSON protocol and one JSONL record per complete original task, ordered by requested_at.",
        "All *_id, *_ref, *_sha256, project_key, needs and evidence IDs are lowercase SHA256. No private text.",
        "UTC seconds YYYY-MM-DDTHH:MM:SSZ. Window [start,end). evidence_cutoff <= requested_at.",
        "Use the vault-bound project_key from assist status. baseline_version is base. "
        "candidate_version matches [A-Za-z0-9_-]{1,64} and differs from base.",
        "approval_ref covers real data, review, consent and scope. experiment_ref binds the hypothesis, "
        "single change, supporting and counter evidence, known failures, roster and independent reviewers.",
        "environment_ref binds the frozen model, binary, corpus, settings and budgets shared across arms.",
        "independent is false for opened batches. excluded_sessions includes all development or exposed sessions.",
        "min_sessions is the preregistered minimum of contributing source sessions per gated rate (integer >= 2).",
        "Budgets are positive integers. end_ms measures host request through usable evidence. Tokens and calls "
        "are nonnegative integer counts. optional_tokens and model_input_tokens require actual model readings.",
        "review_ref binds the independent labels and their task. should_silence is independently judged (bool). "
        "needs, required_evidence, excluded_sessions, covered and evidence are lists of distinct hashes. "
        "needs includes only unstated needs already knowable at the request.",
        "results maps baseline and candidate to their receipts. context_sha256 covers original input, prior user "
        "turns, project, environment and cutoff only. receipt_ref binds task, version, selection, reason and proof.",
        "offline/shadow require both arms and omission (bool). It grades an avoidable first-answer omission. "
        "first_pass grades the first answer against the independent acceptance criteria. hints are proposed.",
        "trial requires only the assigned arm and repeat (bool). It counts actual repeated supplementation "
        "of already knowable information, excluding new goals. first_pass is actual first acceptance. "
        "hints contain only confirmed new displays. [] means confirmed silence. null means unobservable.",
        "hints lists one grade per new hint. useful requires independent evidence of correctness and utility. "
        "covered is a subset of needs. evidence lists all preserved valid source versions. critical lists breaches.",
        "Missing verdict, attribution or cost is null. Unknown hints stay in accuracy's denominator. Unknown "
        "repeats and unobservable quiet exposures are excluded from their respective denominators and block passage.",
        "trial assignment is candidate if SHA256(project_key/candidate_version/task_id) starts below 0x80.",
    ])


def check(condition, message):
    if not condition:
        raise ValueError(message)


def unique_object(items):
    obj = dict(items)
    check(len(obj) == len(items), "duplicate key")
    return obj


def parse(raw):
    try:
        return json.loads(raw.decode("utf-8"), object_pairs_hook=unique_object)
    except (UnicodeError, json.JSONDecodeError, RecursionError) as exc:
        raise ValueError("invalid JSON") from exc


def fields(obj, expected):
    check(type(obj) is dict and obj.keys() == set(expected), "unexpected or missing fields")


def digest(value):
    check(type(value) is str and re.fullmatch("[0-9a-f]{64}", value), "invalid digest")
    return value


def ids(values):
    check(type(values) is list, "expected digest array")
    result = {digest(value) for value in values}
    check(len(result) == len(values), "repeated digest")
    return result


def timestamp(value):
    try:
        parsed = datetime.strptime(value, "%Y-%m-%dT%H:%M:%SZ")
    except (TypeError, ValueError) as exc:
        raise ValueError("invalid UTC timestamp") from exc
    check(value == parsed.strftime("%Y-%m-%dT%H:%M:%SZ"), "invalid UTC timestamp")
    return value


def freeze(path, now):
    plan = parse(path.read_bytes())
    fields(plan, PROTOCOL)
    for key in ("project_key", "approval_ref", "experiment_ref", "environment_ref"):
        digest(plan[key])
    ids(plan["excluded_sessions"])
    check(type(plan["independent"]) is bool, "invalid independence flag")
    version = plan["candidate_version"]
    check(type(version) is str and re.fullmatch("[A-Za-z0-9_-]{1,64}", version), "invalid version")
    check(plan["baseline_version"] == "base" and version != "base", "invalid policy pair")
    check(plan["mode"] in ("offline", "shadow", "trial") and plan["change"] in CHANGES, "invalid policy")
    for key in ("time_budget_ms", "output_budget_tokens", "min_sessions"):
        check(type(plan[key]) is int and 0 < plan[key] <= 2**53, "invalid budget or sample size")
    check(plan["min_sessions"] >= 2, "two or more source sessions required")
    start, end, frozen = (timestamp(plan[k]) for k in ("window_start", "window_end", "frozen_at"))
    check(start < end and frozen <= now, "invalid observation window")
    check(plan["mode"] == "offline" or frozen <= start, "late protocol freeze")
    scoring = sha256(Path(__file__).read_bytes()).hexdigest()
    payload = dict(schema=SCHEMA, plan=plan, rules=RULES, scoring_sha256=scoring)
    key = sha256(json.dumps(payload, sort_keys=True, separators=(",", ":")).encode()).hexdigest()
    return plan, dict(schema=SCHEMA, scoring_sha256=scoring, protocol_sha256=key, rules=RULES)


def validate_task(row, plan, protocol, previous, now):
    fields(row, TASK)
    for key in ("task_id", "session_id", "host_id", "review_ref"):
        digest(row[key])
    check(row["protocol_sha256"] == protocol and row["project_key"] == plan["project_key"], "scope mismatch")
    at = timestamp(row["requested_at"])
    check(plan["window_start"] <= at < plan["window_end"] and previous <= at <= now, "out of order or window")
    check(timestamp(row["evidence_cutoff"]) <= at, "future evidence")
    check(type(row["should_silence"]) is bool, "missing quiet label")
    expected = ARMS
    if plan["mode"] == "trial":
        key = "/".join((plan["project_key"], plan["candidate_version"], row["task_id"]))
        expected = ("candidate" if sha256(key.encode()).digest()[0] < 128 else "baseline",)
    fields(row["results"], expected)
    return at


def grade(result, plan, arm, needs, required, quiet):
    repeat = "repeat" if plan["mode"] == "trial" else "omission"
    fields(result, RESULT + [repeat])
    check(result["version"] == plan[arm + "_version"], "policy version mismatch")
    digest(result["context_sha256"])
    digest(result["receipt_ref"])
    for key in (repeat, "first_pass"):
        check(result[key] is None or type(result[key]) is bool, "invalid outcome")
    for key in COSTS:
        value = result[key]
        if value is not None:
            check((type(value) is int or (key == "end_ms" and type(value) is float))
                  and 0 <= value <= 2**53, "invalid measured cost")
    hints, critical = result["hints"], result["critical"]
    check(hints is None or (type(hints) is list and all(h in HINTS for h in hints)), "invalid hints")
    check(critical is None or (type(critical) is list and all(c in CRITICAL for c in critical)), "invalid errors")
    shown = hints or []
    check(not quiet or "useful" not in shown, "inconsistent quiet label")
    covered = ids(result["covered"]) if result["covered"] is not None else set()
    check(covered <= needs, "unknown need")
    evidence = ids(result["evidence"]) if result["evidence"] is not None else None
    losses = len(required - evidence) if evidence is not None else 0
    violation = ((result["end_ms"] or 0) > plan["time_budget_ms"]
                 or (result["output_tokens"] or 0) > plan["output_budget_tokens"]
                 or (result["optional_tokens"] or 0) > RULES["max_optional_tokens"]
                 or (result["extra_model_calls"] or 0) > RULES["max_extra_model_calls"])
    unknown = "unknown" in shown or None in result.values()
    rates = dict(repeat=(result[repeat] is True, result[repeat] is not None),
                 accuracy=(shown.count("useful"), len(shown)),
                 disturbance=(quiet and bool(shown), quiet and hints is not None),
                 coverage=(len(covered), len(needs)), first_pass=(result["first_pass"] is True, 1),
                 hint_coverage=(bool(shown), 1), unknown=(unknown, 1))
    case = dict(unknown=unknown, first_pass=result["first_pass"],
                covered=len(covered) if result["covered"] is not None else None,
                hints=hints, disturbed=quiet and bool(shown) if hints is not None else None,
                critical=critical, evidence_losses=losses if evidence is not None else None,
                budget_violation=violation)
    case[repeat] = result[repeat]
    return rates, case, evidence


def estimate(groups, relative=False):
    """Delete a whole session across both arms, preserving paired covariance."""
    totals = tuple(map(sum, zip(*groups)))

    def value(n, d, other=None, size=None):
        if not d or size == 0:
            return None
        if size is None:
            return n / d
        if relative:
            return (n * size - other * d) / (n * size) if n else None
        return (other * d - n * size) / (d * size)

    point = value(*totals) if totals else None
    ci = None
    count = len(groups)
    if count >= 2 and len(totals) == 2 and point in (0, 1):
        # With fixed denominator weights, P(all zero) <= (1 - mean) ** (1 / max_weight).
        tail = .025 ** (max(d for _, d in groups) / totals[1])
        ci = [0, 1 - tail] if point == 0 else [tail, 1]
    elif count >= 2 and point is not None:
        leave = [value(*(a - b for a, b in zip(totals, group))) for group in groups]
        if None not in leave:
            error = statistics.stdev(leave) * (count - 1) / math.sqrt(count)
            margin = statistics.NormalDist().inv_cdf(.975) * error
            lower = -math.inf if relative else (0 if len(totals) == 2 else -1)
            ci = [max(lower, point - margin), min(1, point + margin)]
    return dict(value=point, ci95=ci)


def compare(clusters, metrics):
    metrics["delta"] = {}
    for name in RATES:
        groups = []
        for arm in ARMS:
            by_session = {key: (v[name], v[name + "_den"]) for key, v in clusters[arm].items()
                          if v[name + "_den"]}
            groups.append(by_session)
            values = list(by_session.values())
            score = estimate(values)
            metrics[arm][name] = dict(numerator=sum(n for n, _ in values), denominator=sum(d for _, d in values),
                                      sessions=len(values), rate=score["value"], ci95=score["ci95"])
        left, right = groups
        paired = [left.get(s, (0, 0)) + right.get(s, (0, 0)) for s in sorted(left.keys() | right.keys())]
        metrics["delta"][name] = estimate(paired)
        if name == "repeat":
            metrics["repeat_reduction"] = estimate(paired, relative=True)


def blockers(plan, metrics, independent, now):
    reasons = []
    if not independent:
        reasons.append("exposed_or_development_batch")
    if now < plan["window_end"]:
        reasons.append("open_window")
    for arm in ARMS:
        for key in ("critical_errors", "evidence_losses", "budget_violations", "unknown_tasks"):
            if metrics[arm][key]:
                reasons.append(arm + "_" + key)
        for name in ("repeat", "coverage", "first_pass", "disturbance", "accuracy"):
            if arm == "baseline" and name == "accuracy":
                continue  # The current version may never offer a hint.
            if metrics[arm][name]["sessions"] < plan["min_sessions"]:
                reasons.append(arm + "_insufficient_" + name)
    candidate = metrics["candidate"]
    if (candidate["accuracy"]["rate"] or 0) < RULES["min_accuracy"]:
        reasons.append("accuracy_below_target")
    if candidate["disturbance"]["rate"] is None or candidate["disturbance"]["rate"] > RULES["max_disturbance"]:
        reasons.append("disturbance_above_target_or_unknown")
    reduction = metrics["repeat_reduction"]
    if metrics["baseline"]["repeat"]["rate"] == 0:
        if candidate["repeat"]["rate"] != 0:
            reasons.append("zero_baseline_not_preserved")
    elif reduction["value"] is None or reduction["value"] < RULES["min_relative_reduction"]:
        reasons.append("repeat_target_unmet")
    elif not reduction["ci95"] or reduction["ci95"][0] < 0:
        reasons.append("repeat_regression_possible")
    for name in ("coverage", "first_pass"):
        delta = metrics["delta"][name]
        if (delta["value"] is None
                or (name == "coverage" and delta["value"] <= RULES["min_coverage_gain_exclusive"])
                or (name == "first_pass" and delta["value"] < RULES["min_first_pass_gain"])):
            reasons.append(name + "_target_unmet")
        elif not delta["ci95"] or delta["ci95"][0] < 0:
            reasons.append(name + "_regression_possible")
    return reasons


def summarize_costs(costs):
    summary = {}
    for key in COSTS:
        measured = sorted(costs[key])
        summary[key] = dict(measured=len(measured), total=sum(measured) if measured else None)
        if key == "end_ms" and measured:
            for percentile in (50, 95, 99):
                summary[key]["p" + str(percentile)] = measured[math.ceil(len(measured) * percentile / 100) - 1]
    return summary


def evaluate(stream, plan, report, now):
    raw = sha256()
    cases, tasks, reviews, receipts = [], set(), set(), set()
    sessions, excluded = set(), set(plan["excluded_sessions"])
    clusters = {arm: defaultdict(Counter) for arm in ARMS}
    costs = {arm: defaultdict(list) for arm in ARMS}
    hosts = {arm: set() for arm in ARMS}
    observable = {arm: set() for arm in ARMS}
    metrics = {arm: dict(tasks=0, critical_errors=0, evidence_losses=0, unknown_tasks=0, budget_violations=0,
                         wrong_hints=0, duplicate_hints=0, unknown_hints=0) for arm in ARMS}
    previous = ""
    for line, data in enumerate(stream, 1):
        raw.update(data)
        try:
            row = parse(data)
            previous = validate_task(row, plan, report["protocol_sha256"], previous, now)
            check(row["task_id"] not in tasks and row["review_ref"] not in reviews, "duplicate task or review")
            tasks.add(row["task_id"])
            reviews.add(row["review_ref"])
            sessions.add(row["session_id"])
            needs, required = ids(row["needs"]), ids(row["required_evidence"])
            results = row["results"]
            case = dict(line=line, should_silence=row["should_silence"], needs=len(needs))
            for arm in ARMS:
                if arm not in results:
                    continue
                result = results[arm]
                rates, case[arm], evidence = grade(result, plan, arm, needs, required, row["should_silence"])
                if evidence is not None:
                    required.update(evidence)  # Preserve valid baseline evidence on the same replayed task.
                check(result["receipt_ref"] not in receipts, "reused receipt")
                receipts.add(result["receipt_ref"])
                hosts[arm].add(row["host_id"])
                if result["hints"] is not None:
                    observable[arm].add(row["host_id"])
                cluster = clusters[arm][row["session_id"]]
                for name, (n, d) in rates.items():
                    cluster[name] += n
                    cluster[name + "_den"] += d
                for key in COSTS:
                    if result[key] is not None:
                        costs[arm][key].append(result[key])
                m = metrics[arm]
                m["tasks"] += 1
                m["critical_errors"] += len(result["critical"] or [])
                m["evidence_losses"] += case[arm]["evidence_losses"] or 0
                m["unknown_tasks"] += case[arm]["unknown"]
                m["budget_violations"] += case[arm]["budget_violation"]
                for kind in ("wrong", "duplicate", "unknown"):
                    m[kind + "_hints"] += (result["hints"] or []).count(kind)
            if len(results) == 2:
                check(results["baseline"]["context_sha256"] == results["candidate"]["context_sha256"],
                      "unequal replay inputs")
            cases.append(case)
        except ValueError as exc:
            raise ValueError(f"task line {line} has {exc}") from exc
    check(tasks, "empty cohort")
    for arm in ARMS:
        metrics[arm].update(sessions=len(clusters[arm]), costs=summarize_costs(costs[arm]),
                            observable_hosts=len(observable[arm]), total_hosts=len(hosts[arm]))
    compare(clusters, metrics)
    independent = plan["independent"] and sessions.isdisjoint(excluded)
    reasons = blockers(plan, metrics, independent, now)
    live = plan["mode"] == "trial"
    candidate = metrics["candidate"]
    stop = bool(candidate["critical_errors"] or candidate["evidence_losses"])
    report.update({key: plan[key] for key in ("project_key", "baseline_version", "candidate_version", "change",
                  "mode", "window_start", "window_end", "min_sessions", "time_budget_ms", "output_budget_tokens")})
    report.update(input_sha256=raw.hexdigest(), tasks=len(tasks), sessions=len(sessions), independent=independent,
                  critical_errors=candidate["critical_errors"], evidence_losses=candidate["evidence_losses"],
                  unknown_tasks=sum(any(c[a]["unknown"] for a in ARMS if a in c) for c in cases),
                  budget_violations=sum(any(c[a]["budget_violation"] for a in ARMS if a in c) for c in cases),
                  stop=stop, eligible=not reasons, reasons=reasons, promotion_eligible=live and not reasons,
                  promotion_reasons=reasons if live else reasons + ["actual_trial_required"],
                  repeat_measure="observed_repeat" if live else "offline_omission_proxy",
                  first_pass_measure="observed_acceptance" if live else "offline_acceptance_proxy",
                  hint_measure="confirmed_displays" if live else "proposals", metrics=metrics, cases=cases)
    assert sum(metrics[a]["tasks"] for a in ARMS) == len(tasks) * (1 if live else 2)
    assert not report["promotion_eligible"] or (live and not stop and independent and not report["unknown_tasks"])
    return report


def main():
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--spec", action="store_true")
    mode.add_argument("--protocol", type=Path)
    parser.add_argument("--tasks", type=Path)
    parser.add_argument("--protocol-sha256")
    args = parser.parse_args()
    check(bool(args.tasks) == (args.protocol_sha256 is not None) and not (args.spec and args.tasks),
          "scoring requires protocol, tasks and preregistered protocol-sha256")
    if args.spec:
        return spec()
    now = datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
    plan, report = freeze(args.protocol, now)
    if not args.tasks:
        return report
    check(args.protocol_sha256 == report["protocol_sha256"], "frozen protocol mismatch")
    with args.tasks.open("rb") as stream:
        return evaluate(stream, plan, report, now)


if __name__ == "__main__":
    try:
        print(json.dumps(main(), allow_nan=False, sort_keys=True, separators=(",", ":")))
    except (OSError, ValueError) as error:
        print(json.dumps(dict(schema=SCHEMA, error="input unavailable" if isinstance(error, OSError)
                              else str(error))), file=sys.stderr)
        sys.exit(2)
