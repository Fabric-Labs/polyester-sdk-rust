"""Tests for scripts/check_sdk_coverage.py's session-only capability notes.

Run with: python3 -m unittest discover -s scripts -p 'test_*.py'
"""

from __future__ import annotations

import importlib.util
import sys
import tempfile
import unittest
from pathlib import Path

SCRIPTS = Path(__file__).resolve().parent
_spec = importlib.util.spec_from_file_location(
    "check_sdk_coverage", SCRIPTS / "check_sdk_coverage.py"
)
assert _spec and _spec.loader
csc = importlib.util.module_from_spec(_spec)
sys.modules["check_sdk_coverage"] = csc
_spec.loader.exec_module(csc)

TABLE = """\
# header
procedure\taccess
/example.v1.BookService/CreateEntry\tsession
/example.v1.BookService/ListEntries\tsigned
/example.v1.BookService/DeleteEntry\tsession
/example.v1.MarketService/GetTicker\tpublic
"""


class SessionOnlyNoteTest(unittest.TestCase):
    def setUp(self) -> None:
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        self.root = Path(scratch.name)

    def test_the_session_rows_of_the_rpc_auth_table(self) -> None:
        self.assertEqual(csc.load_session_only(self.root), set())
        (self.root / "testdata").mkdir()
        (self.root / csc.RPC_AUTH_PATH).write_text(TABLE)
        self.assertEqual(
            csc.load_session_only(self.root),
            {"/example.v1.BookService/CreateEntry", "/example.v1.BookService/DeleteEntry"},
        )

    def test_a_note_names_the_wrapped_session_only_methods(self) -> None:
        session = {"/example.v1.BookService/CreateEntry", "/example.v1.BookService/DeleteEntry"}
        wrapped = [
            "/example.v1.BookService/ListEntries",
            "/example.v1.BookService/DeleteEntry",
            "/example.v1.BookService/CreateEntry",
        ]
        self.assertEqual(
            csc.session_only_note(wrapped, session),
            "session-only, refused before sending with an API key: CreateEntry, DeleteEntry",
        )
        self.assertIsNone(csc.session_only_note(["/example.v1.BookService/ListEntries"], session))

    def test_the_readme_shows_a_supported_rows_note(self) -> None:
        inner = csc.build_readme_capabilities_inner(
            {
                "capabilities": [
                    {
                        "label": "Book",
                        "supported": True,
                        "note": "session-only, refused: CreateEntry",
                    },
                    {"label": "Resolve", "supported": False, "note": "JWT/session only"},
                    {"label": "Market", "supported": True},
                ]
            }
        )
        self.assertIn("| Book | Yes; session-only, refused: CreateEntry |", inner)
        self.assertIn("| Resolve | No |", inner)
        self.assertIn("| Market | Yes |", inner)


if __name__ == "__main__":
    unittest.main()
