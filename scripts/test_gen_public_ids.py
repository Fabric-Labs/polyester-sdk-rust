"""Tests for scripts/gen_public_ids.py.

Run with: python3 -m unittest discover -s scripts -p 'test_*.py'
"""

from __future__ import annotations

import hashlib
import importlib.util
import json
import sys
import tempfile
import unittest
from pathlib import Path

SCRIPTS = Path(__file__).resolve().parent
_spec = importlib.util.spec_from_file_location("gen_public_ids", SCRIPTS / "gen_public_ids.py")
assert _spec and _spec.loader
gpi = importlib.util.module_from_spec(_spec)
sys.modules["gen_public_ids"] = gpi
_spec.loader.exec_module(gpi)


def _varint(value: int) -> bytes:
    out = bytearray()
    while True:
        byte = value & 0x7F
        value >>= 7
        if value:
            out.append(byte | 0x80)
        else:
            out.append(byte)
            return bytes(out)


def _field(number: int, value: int | bytes | str) -> bytes:
    if isinstance(value, int):
        return _varint(number << 3) + _varint(value)
    data = value.encode() if isinstance(value, str) else value
    return _varint(number << 3 | 2) + _varint(len(data)) + data


def _kind_value(name: str, number: int, prefix: str | None) -> bytes:
    # EnumValueDescriptorProto: name 1, number 2, options 3.
    options = _field(gpi.ID_PREFIX_FIELD, prefix) if prefix is not None else b""
    out = _field(1, name) + _field(2, number)
    return out + (_field(3, options) if options else b"")


def _id_field(name: str, field_type: int, kind: int | None) -> bytes:
    # FieldDescriptorProto: name 1, type 5, options 8.
    out = _field(1, name) + _field(5, field_type)
    if kind is not None:
        out += _field(8, _field(gpi.ID_KIND_FIELD, kind))
    return out


def _message(name: str, *fields: bytes, nested: tuple[bytes, ...] = ()) -> bytes:
    out = _field(1, name) + b"".join(_field(2, f) for f in fields)
    return out + b"".join(_field(3, n) for n in nested)


KINDS = [
    ("ID_KIND_UNSPECIFIED", 0, None),
    ("ID_KIND_ACCOUNT", 1, "acc"),
    ("ID_KIND_ORDER", 2, "ord"),
    ("ID_KIND_TRANSFER", 6, "xfr"),
    ("ID_KIND_FLOW", 39, "flow"),
    ("ID_KIND_UNUSED", 50, "unu"),
]
U64, STRING, FIXED64 = gpi.TYPE_UINT64, gpi.TYPE_STRING, gpi.TYPE_FIXED64


def _descriptor(kinds=KINDS, messages: tuple[bytes, ...] | None = None) -> bytes:
    enum = _field(1, "IdKind") + b"".join(_field(2, _kind_value(*k)) for k in kinds)
    api = _field(1, "polyester/api/options.proto") + _field(2, "polyester.api") + _field(5, enum)
    if messages is None:
        messages = (
            _message(
                "Order",
                _id_field("order_id", FIXED64, 2),
                _id_field("subaccount_id", U64, 1),
                _id_field("symbol_id", 13, None),
                nested=(_message("Leg", _id_field("tx_id", STRING, 6)),),
            ),
            _message("Type", _id_field("flow_id", STRING, 39), _id_field("root_id", STRING, 1)),
        )
    orders = _field(1, "orders/v1/orders.proto") + _field(2, "orders.v1")
    orders += b"".join(_field(4, m) for m in messages)
    return _field(1, api) + _field(1, orders)


class ReadContractTest(unittest.TestCase):
    def test_kinds_and_annotated_fields_are_read(self) -> None:
        contract = gpi.read_contract(_descriptor())
        self.assertEqual(
            contract.kinds,
            {
                "ID_KIND_ACCOUNT": (1, "acc"),
                "ID_KIND_ORDER": (2, "ord"),
                "ID_KIND_TRANSFER": (6, "xfr"),
                "ID_KIND_FLOW": (39, "flow"),
                "ID_KIND_UNUSED": (50, "unu"),
            },
        )
        self.assertEqual(
            sorted((p, path, f, k) for p, path, f, k, _ in contract.fields),
            [
                ("orders.v1", ("Order",), "order_id", 2),
                ("orders.v1", ("Order",), "subaccount_id", 1),
                ("orders.v1", ("Order", "Leg"), "tx_id", 6),
                ("orders.v1", ("Type",), "flow_id", 39),
                ("orders.v1", ("Type",), "root_id", 1),
            ],
        )

    def test_each_kind_takes_the_form_its_fields_carry(self) -> None:
        forms = gpi.kind_forms(gpi.read_contract(_descriptor()))
        self.assertEqual(
            forms,
            {
                # Numeric fields, alongside a bare string one.
                "ID_KIND_ACCOUNT": "U64",
                "ID_KIND_ORDER": "U64",
                "ID_KIND_TRANSFER": "U128",
                # Only string fields: text the API already writes.
                "ID_KIND_FLOW": "Text",
                # No field yet: a number, as most kinds are.
                "ID_KIND_UNUSED": "U64",
            },
        )

    def test_a_kind_without_a_prefix_or_with_a_malformed_one_is_refused(self) -> None:
        for kinds in (
            [("ID_KIND_ORDER", 2, None)],
            [("ID_KIND_ORDER", 2, "ORD")],
            [("ID_KIND_ORDER", 2, "o")],
            [("ID_KIND_ORDER", 2, "ord"), ("ID_KIND_TRIGGER", 3, "ord")],
        ):
            with self.subTest(kinds=kinds), self.assertRaises(gpi.DescriptorError):
                gpi.read_contract(_descriptor(kinds, messages=()))

    def test_a_decimal_kind_on_a_numeric_field_is_refused(self) -> None:
        bad = (_message("Order", _id_field("transfer_id", FIXED64, 6)),)
        with self.assertRaises(gpi.DescriptorError):
            gpi.kind_forms(gpi.read_contract(_descriptor(messages=bad)))


class RenderTest(unittest.TestCase):
    def test_the_registry_names_every_kind_and_field(self) -> None:
        text = gpi.render(gpi.read_contract(_descriptor()), "ab" * 32)
        self.assertIn(f"{gpi.SHA_PREFIX}{'ab' * 32}\n", text)
        self.assertIn('(IdKind::ID_KIND_TRANSFER, "xfr", Form::U128),', text)
        self.assertIn('IdKind::ID_KIND_FLOW => Some(("flow", Form::Text)),', text)
        self.assertIn("IdKind::ID_KIND_UNSPECIFIED => None,", text)
        self.assertIn("pub(crate) mod orders_v1 {", text)
        self.assertIn("pub(crate) mod order {", text)
        self.assertIn("pub(crate) const ORDER_ID: IdKind = IdKind::ID_KIND_ORDER;", text)
        self.assertIn("pub(crate) mod leg {", text)
        self.assertIn("pub(crate) const TX_ID: IdKind = IdKind::ID_KIND_TRANSFER;", text)
        # A message named after a keyword gets a raw identifier.
        self.assertIn("pub(crate) mod r#type {", text)
        self.assertNotIn("SYMBOL_ID", text)

    def test_module_names_follow_the_message_names(self) -> None:
        self.assertEqual(gpi.snake("GetOrderResponse"), "get_order_response")
        self.assertEqual(gpi.snake("HTTPRequest"), "http_request")
        self.assertEqual(gpi.snake("Order"), "order")


class CheckTest(unittest.TestCase):
    def _root(self, sha: str) -> Path:
        root = Path(tempfile.mkdtemp())
        (root / "manifest.json").write_text(json.dumps({"publicDescriptorSha256": sha}))
        return root

    def test_the_registry_follows_the_pinned_descriptor(self) -> None:
        data = _descriptor()
        sha = hashlib.sha256(data).hexdigest()
        root = self._root(sha)
        source = root / "public.pb"
        source.write_bytes(data)
        self.assertNotEqual(gpi.check(root), [])
        gpi.write(root, source)
        self.assertEqual(gpi.check(root), [])
        self.assertEqual(gpi.check(root, source), [])
        # A contract update without a rewrite fails the check.
        (root / "manifest.json").write_text(json.dumps({"publicDescriptorSha256": "cd" * 32}))
        self.assertEqual(len(gpi.check(root)), 1)

    def test_a_descriptor_the_manifest_does_not_pin_is_refused(self) -> None:
        root = self._root("cd" * 32)
        source = root / "public.pb"
        source.write_bytes(_descriptor())
        with self.assertRaises(gpi.DescriptorError):
            gpi.write(root, source)


if __name__ == "__main__":
    unittest.main()
