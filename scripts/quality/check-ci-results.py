"""Require all CI checks selected for the tested revision to succeed."""

import json
import os
import sys


COMPOSE_LANES = ("compose-core", "compose-business", "compose-novamotion", "compose-oidc")
FULL_EVENTS = {"schedule", "workflow_dispatch"}


def compose_selection(event, needs):
    baseline = needs.get("impact", {}).get("outputs", {}).get("article_baseline")
    errors = []
    if event == "pull_request" and baseline not in ("true", "false"):
        errors.append("impact: missing or invalid article_baseline selection")
    full = event in FULL_EVENTS
    expected = {
        "impact": "success" if event == "pull_request" else "skipped",
        "rust": "success",
        **dict.fromkeys(COMPOSE_LANES, "success" if full else "skipped"),
    }
    core = full or (event == "pull_request" and baseline == "true")
    expected["compose-core"] = expected["compose-images"] = "success" if core else "skipped"
    return expected, errors


def check_compose(event, needs, attempt):
    expected, errors = compose_selection(event, needs)
    errors.extend(check_results(needs, expected))
    for lane in COMPOSE_LANES:
        job = needs.get(lane, {})
        if job.get("result") == "success" and job.get("outputs", {}).get("attempt") != attempt:
            errors.append(f"{lane}: evidence must come from attempt {attempt}; re-run all jobs")
    return errors


def check_results(needs, expected_results):
    return [
        f"{name}: expected {expected}, got {actual}"
        for name, expected in expected_results.items()
        if (actual := needs.get(name, {}).get("result", "missing")) != expected
    ]


def check(event, needs, attempt):
    expected, errors = compose_selection(event, needs)
    expected.update(dict.fromkeys(("infra", "contracts", "audit", "compose"), "success"))
    expected.update(dict.fromkeys(
        ("coverage", "service-images", "registry-image"),
        "success" if event in FULL_EVENTS else "skipped",
    ))
    errors.extend(check_results(needs, expected))
    if (needs.get("compose", {}).get("result") == "success"
            and needs["compose"].get("outputs", {}).get("attempt") != attempt):
        errors.append(f"compose: evidence must come from attempt {attempt}; re-run all jobs")
    return errors


if __name__ == "__main__":
    event = os.environ["GITHUB_EVENT_NAME"]
    needs = json.loads(os.environ["NEEDS_JSON"])
    attempt = os.environ["GITHUB_RUN_ATTEMPT"]
    if sys.argv[1:] == ["compose"]:
        errors = check_compose(event, needs, attempt)
    elif not sys.argv[1:]:
        errors = check(event, needs, attempt)
    else:
        sys.exit("Expected no arguments for the quality gate, or 'compose'")
    if errors:
        print("\n".join(errors), file=sys.stderr)
        sys.exit(1)
    print("All selected CI checks passed")
