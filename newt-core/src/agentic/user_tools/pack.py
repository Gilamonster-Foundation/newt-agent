"""Build one Newt tool per decorated function, without importing supplied code.

The CLI invokes this file as an isolated Python program. The wheel exposes
the same newt_tool decorator for functions the operator owns.
"""

from __future__ import annotations

import ast
import functools
import inspect
import json
import re
import sys
import textwrap
from pathlib import Path
from typing import Any, Callable

_SCHEMA_TYPES = {
    "str": "string",
    "int": "integer",
    "float": "number",
    "bool": "boolean",
    "dict": "object",
}

# The installed file runs in an isolated interpreter, without the wheel.
# The host independently checks this input and the returned envelope.
_ENTRY = """
def _newt_invoke(function, schema):
    import json
    import sys

    def accepts(spec, value):
        kind = spec["type"]
        if kind == "array":
            return isinstance(value, list) and all(accepts(spec["items"], x) for x in value)
        if kind == "number":
            return type(value) in (int, float)
        return type(value) is {"integer": int, "boolean": bool, "object": dict, "string": str}[kind]

    try:
        args = json.load(sys.stdin)
        fields = schema["properties"]
        if (not isinstance(args, dict) or set(args) - fields.keys()
                or set(schema["required"]) - args.keys()
                or not all(accepts(fields[key], value) for key, value in args.items())):
            raise ValueError("invalid tool arguments")
        value = function(**args)
        text = value if isinstance(value, str) else json.dumps(value, allow_nan=False)
        status = "success"
    except Exception:
        status, text = "error", "The tool rejected its arguments or could not complete."
    print(json.dumps({"status": status, "content": [{"text": text}]}))
"""


def _schema(annotation: ast.expr | None) -> dict[str, Any]:
    if isinstance(annotation, ast.Name) and annotation.id in _SCHEMA_TYPES:
        return {"type": _SCHEMA_TYPES[annotation.id]}
    if (
        isinstance(annotation, ast.Subscript)
        and isinstance(annotation.value, ast.Name)
        and annotation.value.id == "list"
    ):
        return {"type": "array", "items": _schema(annotation.slice)}
    raise ValueError("Use str, int, bool, float, dict or list[T] parameters.")


def _descriptions(doc: str) -> dict[str, str]:
    args = {}
    for line in doc.partition("\nArgs:\n")[2].splitlines():
        if not line.startswith((" ", "\t")):
            break
        name, sep, text = line.strip().partition(":")
        if sep:
            args[name.partition(" ")[0]] = text.strip()
    return args


def _parameters(func: ast.FunctionDef, doc: str) -> dict[str, Any]:
    args = func.args
    if args.posonlyargs or args.vararg or args.kwarg:
        raise ValueError("Tool parameters must have individual names.")
    parameters = [*args.args, *args.kwonlyargs]
    if len({arg.arg for arg in parameters}) != len(parameters):
        raise ValueError("Duplicate tool parameter.")
    defaults: list[ast.expr | None] = [None] * (len(args.args) - len(args.defaults))
    defaults.extend([*args.defaults, *args.kw_defaults])
    descriptions = _descriptions(doc)
    fields = {}
    required = []
    for param, default in zip(parameters, defaults):
        field = _schema(param.annotation)
        if param.arg in descriptions:
            field["description"] = descriptions[param.arg]
        if default is None:
            required.append(param.arg)
        else:
            value = ast.literal_eval(default)
            if (
                type(value) not in (int, float, str, bool)
                or _SCHEMA_TYPES[type(value).__name__] != field["type"]
            ):
                raise ValueError("Use scalar defaults matching the annotation.")
            field["default"] = value
        fields[param.arg] = field
    return {
        "type": "object",
        "properties": fields,
        "required": required,
        "additionalProperties": False,
    }


def _manifest(func: ast.FunctionDef) -> tuple[dict[str, Any], str]:
    if "__" in func.name or not re.fullmatch("[A-Za-z][A-Za-z_0-9]{0,58}", func.name):
        raise ValueError("Use a short ASCII tool name.")
    if len(func.decorator_list) != 1:
        raise ValueError("Each tool needs exactly one @newt_tool decorator.")
    call = func.decorator_list[0]
    if not (
        isinstance(call, ast.Call)
        and isinstance(call.func, ast.Name)
        and call.func.id == "newt_tool"
        and not call.args
        and len(call.keywords) == 1
        and call.keywords[0].arg == "caveats"
    ):
        raise ValueError("Use @newt_tool(caveats={...}).")
    grants = ast.literal_eval(call.keywords[0].value)
    if not isinstance(grants, dict):
        raise ValueError("Declare a literal caveat mapping.")
    grants.setdefault("exec", {"only": ["python3"]})
    if grants["exec"] != {"only": ["python3"]}:
        raise ValueError("Python tools can request only the Python interpreter.")
    if set(grants) - {"exec", "fs_read", "fs_write", "net"}:
        raise ValueError("Unknown tool capability.")
    for axis in ("fs_write", "net"):
        if grants.get(axis, "none") not in ("none", {"only": []}):
            raise ValueError("User tools cannot write files or request network access.")
    reads = grants.get("fs_read", "none")
    if reads != "none":
        if (
            not isinstance(reads, dict)
            or set(reads) != {"only"}
            or not isinstance(reads["only"], list)
        ):
            raise ValueError("Declare reads with an explicit only list.")
        for path in reads["only"]:
            if not isinstance(path, str) or (
                path != "."
                and (
                    not path.isprintable()
                    or ":" in path
                    or "\\" in path
                    or any(part in ("", ".", "..") for part in path.split("/"))
                )
            ):
                raise ValueError("Use workspace-relative read grants.")
    doc = ast.get_docstring(func) or ""
    if not doc.strip():
        raise ValueError("Give the tool a docstring describing its purpose.")
    return {
        "name": func.name,
        "description": doc.strip().splitlines()[0],
        "parameters": _parameters(func, doc),
        "caveats": grants,
    }, doc


def package(source: str) -> list[dict[str, str]]:
    """Produce manifests and runner text from syntax alone."""
    try:
        tree = ast.parse(source)
    except SyntaxError as error:
        raise ValueError("Invalid Python tool source.") from error
    bundles = []
    names: set[str] = set()
    for node in tree.body:
        if (
            isinstance(node, ast.ImportFrom)
            and not node.level
            and len(node.names) == 1
            and node.names[0].asname is None
            and (node.module, node.names[0].name)
            in (
                ("newt_agent", "newt_tool"),
                ("__future__", "annotations"),
            )
        ):
            continue
        if not isinstance(node, ast.FunctionDef):
            raise ValueError("Place imports inside the decorated function.")
        spec, doc = _manifest(node)
        if node.name in names:
            raise ValueError("Each tool must have a distinct name.")
        names.add(node.name)
        header = json.dumps(spec, allow_nan=False)
        node.decorator_list = []
        runner = (
            "from __future__ import annotations\n"
            + ast.unparse(node)
            + "\n"
            + _ENTRY
            + f"\n_newt_invoke({node.name}, {spec['parameters']!r})\n"
        )
        bundles.append({"document": f"---\n{header}\n---\n{doc}\n", "runner": runner})
    if not bundles:
        raise ValueError("No tools declared.")
    return bundles


def newt_tool(*, caveats: dict[str, Any]) -> Callable[..., Any]:
    """Decorate a typed function. Call function.write(root) to install it."""

    def decorate(func: Callable[..., Any]) -> Any:
        [bundle] = package(textwrap.dedent(inspect.getsource(func)))
        declared = json.loads(bundle["document"].splitlines()[1])
        if declared["caveats"] != {"exec": {"only": ["python3"]}, **caveats}:
            raise ValueError("Tool declaration differs from its source.")

        @functools.wraps(func)
        def wrapped(*args: Any, **kwargs: Any) -> Any:
            return func(*args, **kwargs)

        def write(root: str | Path) -> Path:
            target = Path(root) / str(declared["name"])
            target.mkdir(parents=True, mode=0o700)
            (target / "run.py").write_text(bundle["runner"], encoding="utf-8")
            (target / "TOOL.md").write_text(bundle["document"], encoding="utf-8")
            return target

        setattr(wrapped, "write", write)
        return wrapped

    return decorate


if __name__ == "__main__":
    json.dump(package(json.load(sys.stdin)), sys.stdout)

# Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 12:42 EST | Date: 2026-12-26
