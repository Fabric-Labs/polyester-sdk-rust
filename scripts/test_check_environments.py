"""Tests for check_environments.py. Offline: registry lookups are stubbed."""

from __future__ import annotations

import json
import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

import check_environments as ce  # noqa: E402


def _never(version: str) -> bool:
    raise AssertionError(f"looked up {version} for a file that sets no minimum")


def _file(**entries: object) -> str:
    data: dict[str, object] = {name: {"minimum": None} for name in ce.ENVIRONMENTS}
    data.update(entries)
    return json.dumps(data)


class Released:
    """A registry that has exactly ``versions``, recording each lookup."""

    def __init__(self, *versions: str) -> None:
        self.versions = set(versions)
        self.asked: list[str] = []

    def __call__(self, version: str) -> bool:
        self.asked.append(version)
        return version in self.versions


class CommittedFile(unittest.TestCase):
    def test_the_committed_file_is_well_formed(self) -> None:
        # Whether a minimum is released is the registry's answer, which the
        # entry point below asks. Here every version counts as released, so
        # the test keeps passing once the file sets a minimum.
        text = (ce.ROOT / ce.FILE_NAME).read_text()
        ecosystem = ce.detect_ecosystem(ce.ROOT)
        self.assertEqual(ce.check(text, ecosystem, lambda version: True), [])

    def test_the_main_entry_point_accepts_the_committed_file(self) -> None:
        self.assertEqual(ce.main(["--root", str(ce.ROOT)]), 0)


class Shape(unittest.TestCase):
    def problems(self, text: str) -> list[str]:
        return ce.check(text, "rust", _never)

    def test_null_minimums_are_valid(self) -> None:
        self.assertEqual(self.problems(_file()), [])

    def test_a_missing_environment(self) -> None:
        data = json.loads(_file())
        del data["testnet"]
        self.assertEqual(self.problems(json.dumps(data)), ["missing environment(s): testnet"])

    def test_an_extra_environment(self) -> None:
        self.assertEqual(
            self.problems(_file(staging={"minimum": None})), ["unknown environment(s): staging"]
        )

    def test_an_extra_key_in_an_environment(self) -> None:
        problems = self.problems(_file(mainnet={"minimum": None, "latest": None}))
        self.assertEqual(
            problems, ["mainnet must have exactly one key, minimum (has: latest, minimum)"]
        )

    def test_an_environment_without_minimum(self) -> None:
        problems = self.problems(_file(devnet={}))
        self.assertEqual(problems, ["devnet must have exactly one key, minimum (has: none)"])

    def test_wrong_types(self) -> None:
        for entry, problem in (
            ("1.2.3", "devnet must be an object with one key, minimum"),
            (None, "devnet must be an object with one key, minimum"),
            ({"minimum": 1}, "devnet.minimum must be null or a version string"),
            ({"minimum": True}, "devnet.minimum must be null or a version string"),
            ({"minimum": ["1.2.3"]}, "devnet.minimum must be null or a version string"),
        ):
            with self.subTest(entry=entry):
                self.assertEqual(self.problems(_file(devnet=entry)), [problem])

    def test_not_an_object(self) -> None:
        self.assertEqual(
            self.problems("[]"), ["environments.json must be an object of environments"]
        )

    def test_not_json(self) -> None:
        (problem,) = self.problems('{"devnet": {"minimum": null},}')
        self.assertTrue(problem.startswith("environments.json is not valid JSON"), problem)

    def test_a_repeated_key(self) -> None:
        text = '{"devnet": {"minimum": null}, "devnet": {"minimum": null}, '
        text += '"testnet": {"minimum": null}, "mainnet": {"minimum": null}}'
        (problem,) = self.problems(text)
        self.assertIn("'devnet' appears twice", problem)


class Versions(unittest.TestCase):
    CASES = {
        "go": {
            "valid": ["v1.2.3", "v0.94.7"],
            "devnet": ["v1.2.4-devnet.20261214120000"],
            "malformed": ["1.2.3", "v1.2", "v01.2.3", "v1.2.3 ", "V1.2.3", "v1.2.3+meta", ""],
        },
        "rust": {
            "valid": ["1.2.3", "0.94.7"],
            "devnet": ["1.2.4-devnet.20261214120000"],
            "malformed": ["v1.2.3", "1.2", "01.2.3", "1.2.3-", "1.2.3.dev1", ""],
        },
        "python": {
            "valid": ["1.2.3", "0.94.7", "1.2.3.post1"],
            "devnet": ["1.2.4.dev20261214120000", "1.2.4rc1"],
            "malformed": ["v1.2.3", "1.2.3-devnet.1", "1.2.3.DEV1", "1.2.3+local", "1.02.3", ""],
        },
    }

    def problems(self, ecosystem: str, environment: str, version: str) -> list[str]:
        registry = Released(version)
        problems = ce.check(_file(**{environment: {"minimum": version}}), ecosystem, registry)
        return problems

    def test_a_stable_version_is_accepted_everywhere(self) -> None:
        for ecosystem, cases in self.CASES.items():
            for version in cases["valid"]:
                for environment in ce.ENVIRONMENTS:
                    with self.subTest(ecosystem=ecosystem, version=version, env=environment):
                        self.assertEqual(self.problems(ecosystem, environment, version), [])

    def test_a_devnet_build_is_accepted_only_on_devnet(self) -> None:
        for ecosystem, cases in self.CASES.items():
            for version in cases["devnet"]:
                with self.subTest(ecosystem=ecosystem, version=version):
                    self.assertEqual(self.problems(ecosystem, "devnet", version), [])
                    for environment in ce.STABLE_ONLY:
                        self.assertEqual(
                            self.problems(ecosystem, environment, version),
                            [f"{environment}.minimum {version!r} must be a stable release"],
                        )

    def test_a_malformed_version_is_refused_without_a_lookup(self) -> None:
        for ecosystem, cases in self.CASES.items():
            for version in cases["malformed"]:
                with self.subTest(ecosystem=ecosystem, version=version):
                    text = _file(mainnet={"minimum": version})
                    (problem,) = ce.check(text, ecosystem, _never)
                    self.assertTrue(problem.startswith(f"mainnet.minimum {version!r}"), problem)


class Registry(unittest.TestCase):
    def test_a_set_minimum_must_be_released(self) -> None:
        registry = Released("1.2.3")
        text = _file(mainnet={"minimum": "1.2.4"}, testnet={"minimum": "1.2.3"})
        self.assertEqual(
            ce.check(text, "python", registry),
            ["mainnet.minimum '1.2.4' is not released (not on PyPI)"],
        )
        self.assertEqual(sorted(registry.asked), ["1.2.3", "1.2.4"])

    def test_only_set_minimums_are_looked_up(self) -> None:
        registry = Released("v1.0.0")
        self.assertEqual(ce.check(_file(devnet={"minimum": "v1.0.0"}), "go", registry), [])
        self.assertEqual(registry.asked, ["v1.0.0"])

    def test_an_unreachable_registry_fails_the_check(self) -> None:
        def unreachable(version: str) -> bool:
            raise ce.RegistryError("cannot reach the registry")

        problems = ce.check(_file(devnet={"minimum": "1.0.0"}), "rust", unreachable)
        self.assertEqual(problems, ["devnet.minimum '1.0.0': cannot reach the registry"])


class Detection(unittest.TestCase):
    def test_the_sdk_is_detected_from_its_manifest(self) -> None:
        self.assertIn(ce.detect_ecosystem(ce.ROOT), ce.FORMS)


if __name__ == "__main__":
    unittest.main()
