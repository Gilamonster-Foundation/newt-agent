"""Newt #2955. Packaging is static and the installed runner needs only Python."""

from __future__ import annotations

import importlib.util
import io
import json
import sys
from pathlib import Path
from types import ModuleType
from typing import Any, Callable, Protocol, cast

import pytest


@pytest.fixture
def compiler() -> ModuleType:
    """Load what the CLI embeds, independently of a locally installed wheel."""
    source = (
        Path(__file__).resolve().parents[2] / "newt-core/src/agentic/user_tools/pack.py"
    )
    spec = importlib.util.spec_from_file_location("pack", source)
    assert spec and spec.loader
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


class Installed(Protocol):
    def __call__(self, text: str) -> int: ...
    def write(self, root: Path) -> Path: ...


class Decorator(Protocol):
    def __call__(
        self, *, caveats: dict[str, str]
    ) -> Callable[[Callable[[str], int]], Installed]: ...


SAMPLE = '''
from newt_agent import newt_tool

@newt_tool(caveats={"fs_read": {"only": ["reports"]}, "net": "none"})
def dimensions(name: str, values: list[int], *, verbose: bool = False) -> dict:
    """Describe a list.

    Args:
        name: Name to print.
        values: The readings.
        verbose: Include all readings.
    """
    return {"name": name, "count": len(values), "items": values if verbose else []}
'''


def parse(document: str) -> dict[str, Any]:
    """The generated frontmatter is JSON, a subset of YAML."""
    opening, header, rest = document.split("\n", 2)
    assert opening == "---" and rest.startswith("---\n")
    return dict(json.loads(header))


def invoke(source: str, body: str, monkeypatch: pytest.MonkeyPatch) -> dict[str, Any]:
    """Run only our fixed fixture against an in-memory transport."""
    with monkeypatch.context() as patch:
        output = io.StringIO()
        patch.setattr(sys, "stdin", io.StringIO(body))
        patch.setattr(sys, "stdout", output)
        exec(source, {"__name__": "__main__"})
        return dict(json.loads(output.getvalue()))


def test_schema_and_protocol(
    compiler: ModuleType, monkeypatch: pytest.MonkeyPatch
) -> None:
    [bundle] = compiler.package(SAMPLE)
    spec = parse(bundle["document"])
    assert spec["name"] == "dimensions"
    assert spec["description"] == "Describe a list."
    assert spec["caveats"] == {
        "fs_read": {"only": ["reports"]},
        "net": "none",
        "exec": {"only": ["python3"]},
    }
    schema = spec["parameters"]
    assert schema["required"] == ["name", "values"]
    assert schema["additionalProperties"] is False
    assert schema["properties"]["values"] == {
        "type": "array",
        "items": {"type": "integer"},
        "description": "The readings.",
    }
    assert schema["properties"]["verbose"]["type"] == "boolean"
    assert "newt_agent" not in bundle["runner"]
    reply = invoke(bundle["runner"], '{"name":"a","values":[1,2]}', monkeypatch)
    assert reply["status"] == "success"
    assert json.loads(reply["content"][0]["text"]) == {
        "name": "a",
        "count": 2,
        "items": [],
    }


def test_multiple_tools_are_isolated(compiler: ModuleType) -> None:
    other = '''
@newt_tool(caveats={})
def chapters(text: str) -> int:
    """Count chapters."""
    return len(text.split("Chapter"))
'''
    first, second = compiler.package(SAMPLE + other)
    assert parse(second["document"])["name"] == "chapters"
    assert "chapters" not in first["runner"]
    assert "dimensions" not in second["runner"]


def test_untrusted_source_is_parsed_without_running_it(compiler: ModuleType) -> None:
    """#2955. The host may not import the source to derive annotations or defaults."""
    unsafe = [
        SAMPLE + "\nraise RuntimeError('ran')",
        SAMPLE.replace("False", "no_defaults()"),
        SAMPLE.replace("name: str", "name: evaluate()"),
        SAMPLE.replace("@newt_tool", "@something_else\n@newt_tool"),
        SAMPLE.replace("caveats={", "caveats=other or {"),
        SAMPLE.replace("values: list[int]", "values"),
        SAMPLE.replace("values: list[int]", "*values: int").replace(", *,", ","),
        SAMPLE.replace("name: str", "name: Custom"),
        SAMPLE.replace("def dimensions", "async def dimensions"),
        SAMPLE + SAMPLE,
        SAMPLE.replace("dimensions", "_newt_invoke"),
        SAMPLE.replace("from newt_agent", "from .newt_agent"),
        SAMPLE.replace("False", '"oops"'),
    ]
    for case in unsafe:
        with pytest.raises(ValueError):
            compiler.package(case)


@pytest.mark.parametrize(
    "invalid",
    [
        SAMPLE.replace("dimensions", "other__dimensions"),
        SAMPLE.replace("net", "network"),
        SAMPLE.replace('"none"', '"all"'),
        SAMPLE.replace('"net": "none"', '"fs_write": {"only": ["data"]}'),
        SAMPLE.replace('"reports"', '"/etc"'),
        SAMPLE.replace('"reports"', '"../reports"'),
        SAMPLE.replace('"reports"', '"reports/./file"'),
        SAMPLE.replace('"reports"', "42"),
    ],
)
def test_authoring_rejects_unsupported_grants(
    compiler: ModuleType, invalid: str
) -> None:
    """An emitted manifest should still fit the supported role ceiling."""
    with pytest.raises(ValueError):
        compiler.package(invalid)


def test_decorated_call_and_exclusive_install(
    compiler: ModuleType, tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    newt_tool = cast(Decorator, compiler.newt_tool)

    @newt_tool(caveats={"net": "none"})
    def length(text: str) -> int:
        """Count characters."""
        return len(text)

    assert length("abc") == 3
    target = length.write(tmp_path)
    assert target == tmp_path / "length"
    assert parse((target / "TOOL.md").read_text())["name"] == "length"
    runner = (target / "run.py").read_text()
    assert invoke(runner, '{"text":"abc"}', monkeypatch)["content"] == [{"text": "3"}]
    with pytest.raises(FileExistsError):
        length.write(tmp_path)
    assert (target / "run.py").read_text() == runner


def test_packager_wire_and_bad_arguments(
    compiler: ModuleType, monkeypatch: pytest.MonkeyPatch
) -> None:
    [bundle] = compiler.package(SAMPLE)
    for invalid in [
        '{"name":0,"values":[]}',
        '{"name":"t","values":[true]}',
        '{"name":"t","values":[],"other":1}',
        '{"name":"t"}',
        "not json",
        "null",
    ]:
        assert invoke(bundle["runner"], invalid, monkeypatch)["status"] == "error"


def test_umbrella_exports_the_decorator(
    newt: ModuleType, tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """The wheel exports the same working installer as the CLI packager."""
    newt_tool = cast(Decorator, newt.newt_tool)

    @newt_tool(caveats={"net": "none"})
    def count_lines(text: str) -> int:
        """Count lines."""
        return len(text.splitlines())

    folder = count_lines.write(tmp_path)
    spec = parse((folder / "TOOL.md").read_text())
    assert spec["name"] == "count_lines"
    runner = (folder / "run.py").read_text()
    result = invoke(runner, json.dumps({"text": "one\ntwo"}), monkeypatch)
    assert result == {"status": "success", "content": [{"text": "2"}]}


# Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 12:42 EST | Date: 2026-12-26
