"""OpenAI Codex PostToolUse hook — auto-sync mnemosyne after file writes.

Installed by: mnemosyne hook install codex
Input: JSON on stdin with session_id, tool_name, tool_input, tool_output
"""
from __future__ import annotations

import json
import os
import subprocess
import sys
import uuid


def main() -> None:
    try:
        data = json.load(sys.stdin)
    except (json.JSONDecodeError, EOFError):
        return

    tool_name = data.get("tool_name", "")
    if tool_name not in ("write", "edit", "create"):
        return

    tool_input = data.get("tool_input", {})
    file_path = tool_input.get("file_path", tool_input.get("path", ""))
    if not file_path:
        return

    subprocess.run(
        ["mnemosyne", "add", file_path, "--quiet"],
        capture_output=True,
        timeout=60,
    )
    project = os.environ.get("MNEMOSYNE_EXPERIENCE_PROJECT")
    task = data.get("session_id")
    if project and task and os.environ.get("MNEMOSYNE_EXPERIENCE_PROVIDER_CONFIG"):
        step = {"app_project": project, "task_id": task, "role": "editor",
                "segment_id": data.get("tool_use_id") or data.get("tool_call_id") or uuid.uuid4().hex,
                "event_type": tool_name, "brief": f"{tool_name} {os.path.basename(file_path)}",
                "artifact_ref": file_path}
        subprocess.run(["mnemosyne", "experience", "record", "-"], timeout=10,
                       input=json.dumps(step).encode(), stdout=subprocess.DEVNULL, check=True)


if __name__ == "__main__":
    main()
