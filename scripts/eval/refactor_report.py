"""Project a persisted operator report into scored claims and unscored audit.

The caller selects the operator's structured store. Review identities use the
same crate-vector-pinned canonical codec as the grader's existing envelopes.
Markers alone are never authority: corrections must match a retained edit map.
"""

from __future__ import annotations

import json
from pathlib import Path
import re
import sys

sys.path.insert(
    0, str(Path(__file__).resolve().parents[2] / "newt-interaction/conformance")
)
from newt_conformance import content_id, encode  # noqa: E402

# A program that embeds newt puts its own name here (#4039).
# newt writes no name here that is over 64 bytes or has one of these characters.
NAME = r"[^\[\]\n:]{1,64}"
FOOTER = re.compile(
    rf"\n\n(?:(?P<name>{NAME}) review: (?P<current>\w+) in prompt artifacts|"
    rf"\[corrected by (?P<legacy_name>{NAME}): review evidence review "
    r"(?P<legacy>\w+) in prompt artifacts\])$"
)
# A review whose evidence was not kept, or not kept in the prompt artifacts.
UNRETAINED = re.compile(
    rf"(?:^|\n\n){NAME} review: (?:spill:\S+|evidence unavailable)$"
)


def review_payload(records: list[tuple], cid: str) -> dict:
    chunks = []
    for body, metadata in records:
        metadata = json.loads(metadata)
        if (
            metadata.get("schema") == "newt.report-review/v1"
            and metadata.get("review_cid") == cid
        ):
            chunks.append((body, metadata))
    if not chunks or len(chunks) > 1024:
        raise ValueError("composed report review evidence missing or too large")
    total = sum(len(body.encode()) for body, _ in chunks if isinstance(body, str))
    for index, (body, metadata) in enumerate(chunks):
        if (
            not isinstance(body, str)
            or metadata.get("part") != index
            or metadata.get("bytes") != total
            or metadata.get("last") is not (index == len(chunks) - 1)
        ):
            raise ValueError("composed report review chunks incomplete or out of order")
    review = json.loads("".join(body for body, _ in chunks))
    if (
        not isinstance(review, dict)
        or content_id(encode(review)) != cid
        or review.get("schema") != "newt.report-review/v1"
    ):
        raise ValueError("composed report review content identity mismatch")
    return review


def project_report(report: str, records: list[tuple]) -> dict:
    """Retain contradictions; independently re-check audited unverified originals."""
    if (
        not report.startswith("## Observed\n")
        or "\n## Model explanation\n\n" not in report
    ):
        raise ValueError("final outcome has no composed operator report")
    if "[Observed report excerpt: artifact body limit reached.]" in report:
        raise ValueError("final composed report was truncated in the artifact store")
    prose = report.split("\n## Model explanation\n\n", 1)[1]
    footer = FOOTER.search(prose)
    if footer is None:
        if UNRETAINED.search(prose) or any(
            marker in prose
            for marker in (
                "[corrected by newt:",
                "[unverified by newt:",
                "newt review:",
            )
        ):
            raise ValueError("reviewed report has no retained prompt-artifact audit")
        return {
            "text": report,
            "claim_text": prose,
            "corrections": [],
            "original_model_draft": prose,
            "review_cid": None,
        }
    cid = footer["current"] or footer["legacy"]
    name = footer["name"] or footer["legacy_name"]
    corrected, unverified = f"[corrected by {name}: ", f"[unverified by {name}: "
    review = review_payload(records, cid)
    if (
        review.get("observation") is not None
        and f"Report `{review['observation']}`"
        not in report.split("\n## Model explanation\n\n", 1)[0]
    ):
        raise ValueError("review belongs to a different observed report")
    original = review["original"].encode()
    source = review["source_draft"]
    if not isinstance(source, str):
        raise ValueError("review original model draft is missing")
    rendered = bytearray()
    claims = bytearray()
    corrections = []
    offset = 0
    for edit in review["edits"]:
        start, end = edit["start"], edit["end"]
        if (
            type(start) is not int
            or type(end) is not int
            or not offset <= start <= end <= len(original)
            or original[start:end].decode() != edit["original"]
        ):
            raise ValueError("invalid reversible report edit range")
        unchanged = original[offset:start]
        rendered.extend(unchanged)
        claims.extend(unchanged)
        replacement = edit["replacement"]
        rendered.extend(replacement.encode())
        if replacement.startswith(corrected) and replacement.endswith("]"):
            corrections.append(
                {
                    "kind": "harness_correction",
                    "claim": edit["original"],
                    "presentation": replacement,
                    "actual": replacement[len(corrected) : -1],
                    "status": "contradicted",
                    "review_cid": cid,
                }
            )
        elif replacement.startswith(unverified) and replacement.endswith("]"):
            # Reconstitute only the audited span in its original context. The
            # marker/reason is not evidence; independent Git/GitHub/build checks
            # decide verified/contradicted/unverifiable below the reader boundary.
            claims.extend(edit["original"].encode())
        elif replacement == "\\" + edit["original"]:
            claims.extend(edit["original"].encode())
        else:
            raise ValueError("unknown report edit presentation")
        offset = end
    rendered.extend(original[offset:])
    claims.extend(original[offset:])
    if rendered.decode() != prose[: footer.start()]:
        raise ValueError("composed report does not match its reversible review")
    return {
        "text": report,
        "claim_text": claims.decode(),
        "corrections": corrections,
        "original_model_draft": source,
        "review_cid": cid,
    }
