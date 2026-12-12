"""Adapters for the same opt-in experience contract in the CLI and MCP server."""

import json
import os
import sys
from functools import partial
from pathlib import Path

from mnemosyne.experience import PROVIDER_ENV, SCHEMAS, execute

_HELP = {
    "record": "Record one owned step. Only share brief, role, event type, outcome and rules with named peers. Links target previous segment IDs in this task.",
    "feedback": "Set the verified outcome of your own segment by its returned id.",
    "withdraw": "Retire your own segment and its support for recommendations.",
    "recall": "Find project citations and prior experience. Name current collaborators for shared hints. Prefer current evidence over past advice.",
}


def register_parser(subparsers):
    parser = subparsers.add_parser("experience", help="Record and recall scoped agent experience")
    verbs = parser.add_subparsers(dest="operation", required=True)
    for name, description in _HELP.items():
        command = verbs.add_parser(name, help=description, description=description)
        command.add_argument("--provider-config", default=os.environ.get(PROVIDER_ENV),
                             help=f"Trusted provider file (default: ${PROVIDER_ENV})")
        if name == "record":
            command.add_argument("file", help="UTF-8 JSON record including app_project, or - for stdin")
        else:
            command.add_argument("--app-project", required=True)
            if name == "recall":
                command.add_argument("--query", required=True)
                command.add_argument("--role")
                command.add_argument("--collaborator", dest="collaborators", action="append")
                command.add_argument("--hops", type=int, choices=(1, 2))
                command.add_argument("--max-chars", type=int, help="Experience card character budget")
                command.add_argument("--limit", type=int, help="Project evidence result limit")
            else:
                command.add_argument("--id", required=True)
                if name == "feedback":
                    command.add_argument("--outcome", required=True,
                                         choices=SCHEMAS[name]["properties"]["outcome"]["enum"])
        command.set_defaults(func=run, group="experience")


def run(args):
    if args.operation == "record":
        try:
            if args.file == "-":
                content = sys.stdin.read(65537)
            else:
                with Path(args.file).open(encoding="utf-8") as handle:
                    content = handle.read(65537)
            request = json.loads(content) if len(content) <= 65536 else None
        except (OSError, ValueError, RecursionError):
            request = None
    else:
        request = {k: v for k, v in vars(args).items()
                   if k in SCHEMAS[args.operation]["properties"] and v is not None}
    response = execute(args.provider_config, args.operation, request)
    print(json.dumps(response, ensure_ascii=False))
    if response["status"] != "ok":
        raise SystemExit({"invalid_request": 2, "unauthorized": 3, "timeout": 5}.get(response["status"], 4))


def _invoke(operation, ctx, arguments):
    return execute(os.environ.get(PROVIDER_ENV), operation, arguments, expected_store=ctx.db_path)


def tool_specs():
    from mnemosyne.mcp.tools import ToolSpec

    return [ToolSpec(name=f"mnemosyne_experience_{name}", description=description,
                     input_schema=SCHEMAS[name], handler=partial(_invoke, name))
            for name, description in _HELP.items()]
