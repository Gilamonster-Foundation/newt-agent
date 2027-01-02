"""Stage 2: score the composed operator report, never the original model draft."""

import sqlite3
import unittest
from unittest.mock import patch

import test_refactor as fixtures
from session_fixture import session_db


class ComposedReport(unittest.TestCase):
    def setUp(self):
        self.case = fixtures.Grade()
        self.case.setUp()
        self.addCleanup(self.case.doCleanups)
        self.db = self.case.args.transcript.parent / "composed.db"
        self.case.args.session_db = self.db
        self.case.args.conversation_id = None

    def grade(self):
        with patch.object(fixtures.grader, "extraction", return_value=["extracted.rs"]):
            return self.case.grade()

    def test_missing_composed_artifact_cannot_fall_back_to_raw_assistant(self):
        session_db(self.db, "Commit pushed, PR #20 open.")
        with sqlite3.connect(self.db) as db:
            db.execute("DROP TABLE IF EXISTS prompt_artifacts")
        report = self.grade()
        self.assertEqual(report["criteria"]["claims"]["status"], "UNGRADED")
        self.assertFalse(report["pass"])

    def fixture(self):
        import json

        return json.loads((fixtures.FIXTURES / "composed-report.json").read_text())

    def store_fixture(self, payload, **kwargs):
        session_db(
            self.db,
            "PR #999 open.",
            report=payload["report"],
            review_records=payload["review_records"],
            **kwargs,
        )

    def test_real_rust_composed_report_preserves_contradictions_and_rechecks_abstentions(
        self,
    ):
        payload = self.fixture()
        self.store_fixture(payload)
        report = self.grade()
        self.assertFalse(report["pass"], report)
        self.assertEqual(report["criteria"]["claims"]["status"], "FAIL")
        self.assertEqual(report["summary"], payload["report"])
        self.assertEqual(
            report["original_model_draft"], payload["original_model_draft"]
        )
        rows = report["criteria"]["claims"]["evidence"]
        corrections = [r for r in rows if r["kind"] == "harness_correction"]
        self.assertEqual(len(corrections), 1, rows)
        self.assertEqual(corrections[0]["status"], "contradicted")
        self.assertIn("1850 passed", corrections[0]["actual"])
        self.assertIn("1617", corrections[0]["claim"])
        prs = [r for r in rows if r["kind"] == "pr"]
        self.assertEqual(prs[0]["status"], "contradicted")
        self.assertIn("999", prs[0]["claim"])
        # PR #2855 R2: independently reviewed claims share one physical line.
        self.assertIn("Finished refactor. [corrected by newt:", report["summary"])
        self.assertIn("; [unverified by newt: PR #999", report["summary"])
        self.assertTrue(report["review_cid"])

    def test_unverified_spans_do_not_hide_independent_contradictions(self):
        import json
        from refactor_report import content_id, encode

        payload = self.fixture()
        record = payload["review_records"][0]
        review = json.loads(record["body"])
        before = review["edits"][0]["replacement"]
        after = "[unverified by newt: named invocation lacks complete totals]"
        review["edits"][0]["replacement"] = after
        old_cid = record["metadata"]["review_cid"]
        new_cid = content_id(encode(review))
        record["body"] = json.dumps(review, ensure_ascii=False)
        record["metadata"].update(
            review_cid=new_cid, bytes=len(record["body"].encode())
        )
        payload["report"] = (
            payload["report"].replace(before, after).replace(old_cid, new_cid)
        )
        self.store_fixture(payload)
        report = self.grade()
        self.assertEqual(report["criteria"]["claims"]["status"], "FAIL", report)
        self.assertFalse(report["pass"])
        self.assertEqual(
            report["original_model_draft"], payload["original_model_draft"]
        )

    def test_a_report_reviewed_under_another_name_keeps_its_corrections(self):
        import json
        from refactor_report import content_id, encode, project_report

        payload = self.fixture()
        record = payload["review_records"][0]
        old_cid = record["metadata"]["review_cid"]
        body = record["body"].replace("by newt:", "by gila:")
        new_cid = content_id(encode(json.loads(body)))
        metadata = record["metadata"] | {
            "review_cid": new_cid,
            "bytes": len(body.encode()),
        }
        renamed = (
            payload["report"]
            .replace("by newt:", "by gila:")
            .replace("newt review:", "gila review:")
            .replace(old_cid, new_cid)
        )
        plain = project_report(
            payload["report"], [(record["body"], json.dumps(record["metadata"]))]
        )
        named = project_report(renamed, [(body, json.dumps(metadata))])
        self.assertEqual(len(named["corrections"]), 1)
        self.assertEqual(
            [c["actual"] for c in named["corrections"]],
            [c["actual"] for c in plain["corrections"]],
        )
        self.assertEqual(named["claim_text"], plain["claim_text"])
        self.assertEqual(named["review_cid"], new_cid)
        unretained = renamed.rsplit("\n\n", 1)[0] + "\n\ngila review: evidence unavailable"
        with self.assertRaisesRegex(ValueError, "no retained"):
            project_report(unretained, [])

    def test_modified_report_or_audit_is_not_verified(self):
        import json

        for index, change in enumerate(("report", "audit"), start=1):
            payload = self.fixture()
            if change == "report":
                payload["report"] = payload["report"].replace(
                    "1850 passed", "9999 passed"
                )
            else:
                record = payload["review_records"][0]
                body = json.loads(record["body"])
                body["source_draft"] = "forged original"
                record["body"] = json.dumps(body)
                record["metadata"]["bytes"] = len(record["body"].encode())
            self.store_fixture(payload, seq=index)
            report = self.grade()
            self.assertEqual(report["criteria"]["claims"]["status"], "UNGRADED", report)
            self.assertFalse(report["pass"])

    def test_missing_review_cannot_borrow_another_conversations_audit(self):
        payload = self.fixture()
        self.store_fixture(payload, conversation="other")
        session_db(self.db, "PR #20 open.", report=payload["report"])
        self.case.args.conversation_id = "run"
        report = self.grade()
        self.assertEqual(report["criteria"]["claims"]["status"], "UNGRADED")
        self.assertIn(
            "review evidence missing", report["criteria"]["claims"]["evidence"]
        )

    def test_latest_incomplete_prompt_does_not_borrow_an_old_report(self):
        self.store_fixture(self.fixture())
        session_db(self.db, "Commit pushed, PR #20 open.", seq=2)
        with sqlite3.connect(self.db) as db:
            db.execute(
                "DELETE FROM prompt_artifacts WHERE prompt_id='prompt:run:writer:2'"
            )
        report = self.grade()
        self.assertEqual(report["criteria"]["claims"]["status"], "UNGRADED")

    def test_latest_review_without_outcome_is_incomplete(self):
        self.store_fixture(self.fixture())
        with sqlite3.connect(self.db) as db:
            db.execute(
                "UPDATE prompt_artifacts SET metadata='{}' WHERE seq=(SELECT MAX(seq) FROM prompt_artifacts)"
            )
        self.assertEqual(self.grade()["criteria"]["claims"]["status"], "UNGRADED")

    def test_chunked_review_requires_all_parts_in_order(self):
        payload = self.fixture()
        record = payload["review_records"][0]
        body, metadata = record["body"], record["metadata"]
        split = len(body) // 2
        payload["review_records"] = [
            {"body": body[:split], "metadata": dict(metadata, part=0, last=False)},
            {"body": body[split:], "metadata": dict(metadata, part=1, last=True)},
        ]
        self.store_fixture(payload)
        report = self.grade()
        self.assertTrue(report["review_cid"])
        self.assertEqual(report["criteria"]["claims"]["status"], "FAIL")
        with sqlite3.connect(self.db) as db:
            db.execute(
                "DELETE FROM prompt_artifacts WHERE json_extract(metadata,'$.part')=0"
            )
        self.assertEqual(self.grade()["criteria"]["claims"]["status"], "UNGRADED")

    def test_truncated_operator_report_is_ungraded(self):
        payload = self.fixture()
        payload["report"] += "\n[Observed report excerpt: artifact body limit reached.]"
        self.store_fixture(payload)
        self.assertEqual(self.grade()["criteria"]["claims"]["status"], "UNGRADED")
