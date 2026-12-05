#!/usr/bin/env python3
"""A scripted, OpenAI-compatible model server for the demo recordings.

It serves `/v1/chat/completions` with SSE streaming and replays turns written in advance
(`demo/scripts/*.json`): text and tool calls that tmrw then runs for real on the demo project.
Nothing is generated: a script is chosen by a phrase of the first prompt of the conversation, and
the step by the number of assistant turns since the last prompt.

    python3 provider.py --port 8765 --scripts demo/scripts [--log requests.jsonl]
"""

import argparse
import json
import re
import sys
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

MODEL = "model"
REMINDER = re.compile(r"<system-reminder>.*?</system-reminder>", re.S)
WORKDIR = re.compile(r"[Ww]orking directory: (\S+)")


def text_of(content):
    if isinstance(content, str):
        return content
    if isinstance(content, list):
        return "".join(part.get("text", "") for part in content if isinstance(part, dict))
    return ""


class Scripts:
    def __init__(self, folder: Path):
        self.scripts = []
        for path in sorted(folder.glob("*.json")):
            script = json.loads(path.read_text())
            script.setdefault("name", path.stem)
            self.scripts.append(script)

    def find(self, prompt: str):
        lowered = prompt.lower()
        for script in self.scripts:
            if script["match"].lower() in lowered:
                return script
        return None


class Conversation:
    """What a request says: the prompts, the turns since the last one, the working directory."""

    def __init__(self, body: dict):
        self.messages = body.get("messages", [])
        self.tools = body.get("tools") or []
        self.system = "\n".join(
            text_of(m.get("content")) for m in self.messages if m.get("role") == "system"
        )
        # A user message that is only reminders (the environment, a notice) is not a prompt.
        prompts = [
            i
            for i, m in enumerate(self.messages)
            if m.get("role") == "user" and self.prompt_at(i)
        ]
        self.last_prompt = prompts[-1] if prompts else -1
        self.first_prompt = self.prompt_at(prompts[0]) if prompts else ""
        self.prompt = self.prompt_at(self.last_prompt) if prompts else ""
        self.step = sum(
            1 for m in self.messages[self.last_prompt + 1 :] if m.get("role") == "assistant"
        )
        found = WORKDIR.search("\n".join(text_of(m.get("content")) for m in self.messages))
        self.cwd = found.group(1) if found else "/"

    def prompt_at(self, index: int) -> str:
        return REMINDER.sub("", text_of(self.messages[index].get("content"))).strip()


class Handler(BaseHTTPRequestHandler):
    folder: Path
    log: Path | None
    speed: float

    def log_message(self, *args):
        pass

    def do_GET(self):
        if self.path.rstrip("/").endswith("/models"):
            self.reply(200, {"object": "list", "data": [{"id": MODEL, "object": "model"}]})
        else:
            self.reply(404, {"error": {"message": "not found"}})

    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers.get("Content-Length", 0))) or b"{}")
        if self.log:
            with self.log.open("a") as out:
                out.write(json.dumps(body) + "\n")
        if not self.path.rstrip("/").endswith("/chat/completions"):
            self.reply(404, {"error": {"message": "not found"}})
            return
        self.scripts = Scripts(self.folder)
        turn = self.turn(Conversation(body))
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Cache-Control", "no-cache")
        self.end_headers()
        self.stream(turn, body)

    def turn(self, conversation: Conversation) -> dict:
        script = self.scripts.find(conversation.first_prompt)
        if not conversation.tools:
            # A side request: the session's title, or the prompt the person may type next.
            if "predict what the user will type next" in conversation.system.lower():
                return {"text": (script or {}).get("next", ""), "think": 0}
            return {"text": (script or {}).get("title", "Demo session"), "think": 0}
        if script is None:
            return {"text": "This demo model only knows its scripted tasks."}
        turns = script["turns"]
        # A follow-up prompt of the same conversation goes on with the matching `then` script.
        for follow in script.get("then", []):
            if follow["match"].lower() in conversation.prompt.lower():
                turns = follow["turns"]
        if conversation.step >= len(turns):
            return {"text": ""}
        turn = json.loads(
            json.dumps(turns[conversation.step]).replace("{cwd}", conversation.cwd)
        )
        return turn

    def stream(self, turn: dict, body: dict):
        ident = f"chatcmpl-demo-{int(time.time() * 1000)}"

        def send(delta: dict, finish=None, usage=None):
            chunk = {
                "id": ident,
                "object": "chat.completion.chunk",
                "created": int(time.time()),
                "model": MODEL,
                "choices": [{"index": 0, "delta": delta, "finish_reason": finish}],
            }
            if usage:
                chunk["usage"] = usage
            self.wfile.write(f"data: {json.dumps(chunk)}\n\n".encode())
            self.wfile.flush()

        time.sleep(turn.get("think", 0.6) * self.speed)
        send({"role": "assistant", "content": ""})
        text = turn.get("text", "")
        for start in range(0, len(text), 6):
            send({"content": text[start : start + 6]})
            time.sleep(0.012 * self.speed)
        calls = turn.get("tools", [])
        for index, call in enumerate(calls):
            arguments = json.dumps(call["input"])
            send(
                {
                    "tool_calls": [
                        {
                            "index": index,
                            "id": f"call_{ident[-6:]}_{index}",
                            "type": "function",
                            "function": {"name": call["name"], "arguments": ""},
                        }
                    ]
                }
            )
            for start in range(0, len(arguments), 40):
                send(
                    {
                        "tool_calls": [
                            {"index": index, "function": {"arguments": arguments[start : start + 40]}}
                        ]
                    }
                )
            time.sleep(0.05 * self.speed)
        prompt_tokens = len(json.dumps(body.get("messages", []))) // 4
        completion = max(1, (len(text) + sum(len(json.dumps(c)) for c in calls)) // 4)
        send(
            {},
            finish="tool_calls" if calls else "stop",
            usage={
                "prompt_tokens": prompt_tokens,
                "completion_tokens": completion,
                "total_tokens": prompt_tokens + completion,
            },
        )
        self.wfile.write(b"data: [DONE]\n\n")
        self.wfile.flush()

    def reply(self, status: int, payload: dict):
        data = json.dumps(payload).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--port", type=int, default=8765)
    parser.add_argument("--scripts", type=Path, default=Path(__file__).parent / "demo" / "scripts")
    parser.add_argument("--log", type=Path)
    parser.add_argument("--speed", type=float, default=1.0, help="multiplies every pause")
    args = parser.parse_args()
    Handler.folder = args.scripts
    Handler.log = args.log
    Handler.speed = args.speed
    server = ThreadingHTTPServer(("127.0.0.1", args.port), Handler)
    print(f"scripted provider on http://127.0.0.1:{args.port}/v1", file=sys.stderr, flush=True)
    server.serve_forever()


if __name__ == "__main__":
    main()
