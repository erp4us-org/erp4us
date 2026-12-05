"""Offline contract proof for synthetic Solution Designer drafts."""

import argparse
import json
from pathlib import Path
import sys

from jsonschema import Draft202012Validator, ValidationError


CONTRACTS = Path(__file__).resolve().parents[3] / "contracts"
PROPOSALS = CONTRACTS / "proposals"
QUESTIONS = {
    "purchaser": {"article-lookup", "purchase-threshold", "threshold-currency", "threshold-tax-basis"},
    "service-only": {"delivery-scope"},
}
ARTICLE_CAPABILITY = "master-data.article"


class InvalidDraft(ValueError):
    """A cross-reference or discovery invariant failed."""


def unique_object(pairs):
    result = dict(pairs)
    if len(result) != len(pairs):
        raise InvalidDraft("duplicate JSON object member")
    return result


def load_json(path):
    return json.loads(path.read_text(encoding="utf-8"), object_pairs_hook=unique_object)


SCHEMA = load_json(PROPOSALS / "solution-discovery-draft-v1.json")
VALIDATOR = Draft202012Validator(SCHEMA)
DECLARED_CAPABILITIES = frozenset(load_json(CONTRACTS / "manifests/master-data-v1.json")["capabilities"])


def confirmed_answers(draft):
    answers = {answer["question"]: answer for answer in draft["answers"]}
    if len(answers) != len(draft["answers"]) or answers.keys() != QUESTIONS[draft["scenario"]]:
        raise InvalidDraft("answers must cover each question for the scenario exactly once")

    evidence_by_question = {question: {} for question in answers}
    seen_ids = set()
    for evidence in draft["evidence"]:
        evidence_id = evidence["id"]
        if evidence_id in seen_ids or evidence["question"] not in answers:
            raise InvalidDraft("duplicate evidence ID or evidence for another scenario")
        seen_ids.add(evidence_id)
        evidence_by_question[evidence["question"]][evidence_id] = evidence["value"]

    confirmed = {}
    for question, answer in answers.items():
        observations = evidence_by_question[question]
        if set(answer["evidenceRefs"]) != observations.keys():
            raise InvalidDraft(f"{question}: evidence references must cover all and only its observations")
        values = set(observations.values())
        if (len(values) > 1) != (answer["status"] == "contradictory"):
            raise InvalidDraft(f"{question}: contradictory observations must remain contradictory")
        if answer["status"] == "confirmed":
            if values != {answer["value"]}:
                raise InvalidDraft(f"{question}: confirmed answer does not match the evidence")
            confirmed[question] = answer["value"]
    return confirmed


def propose_blueprint(confirmed, declared_capabilities):
    blueprint = []
    if "article-lookup" in confirmed:
        article = {"need": "article-lookup", "answerRef": "article-lookup", "outcome": "excluded"}
        if confirmed["article-lookup"] == "needed":
            article["outcome"] = "gap"
            if ARTICLE_CAPABILITY in declared_capabilities:
                article.update(outcome="mapped", capabilityId=ARTICLE_CAPABILITY)
        blueprint.append(article)
    if "purchase-threshold" in confirmed:
        blueprint.append({"need": "purchase-approval", "answerRef": "purchase-threshold", "outcome": "gap"})
    if "delivery-scope" in confirmed:
        blueprint.extend(
            {"need": need, "answerRef": "delivery-scope", "outcome": outcome}
            for need, outcome in (
                ("manufacturing", "excluded"),
                ("procurement", "excluded"),
                ("service-sales", "gap"),
                ("warehouse", "excluded"),
            )
        )
    return blueprint


def validate_draft(draft):
    VALIDATOR.validate(draft)
    confirmed = confirmed_answers(draft)
    expected_blueprint = propose_blueprint(confirmed, DECLARED_CAPABILITIES)
    if sorted(draft["blueprint"], key=lambda row: row["need"]) != expected_blueprint:
        raise InvalidDraft("blueprint must match the evidence-backed capability mappings, gaps and exclusions")
    review_state = "ready-for-review" if len(confirmed) == len(draft["answers"]) else "needs-clarification"
    if draft["reviewState"] != review_state:
        raise InvalidDraft("review state does not match the open questions")
    return {"reviewState": review_state, "blueprint": expected_blueprint}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("draft", type=Path)
    args = parser.parse_args()
    try:
        result = validate_draft(load_json(args.draft))
    except ValidationError as error:
        print(f"Invalid draft shape at {error.json_path} ({error.validator})", file=sys.stderr)
        return 1
    except InvalidDraft as error:
        print(f"Invalid draft: {error}", file=sys.stderr)
        return 1
    except (OSError, ValueError, RecursionError):
        print("Cannot read draft as JSON", file=sys.stderr)
        return 1
    print(json.dumps(result, indent=2))
    return 0


if __name__ == "__main__":
    sys.exit(main())
