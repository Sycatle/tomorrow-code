import { FitAddon } from "@xterm/addon-fit";
import { Terminal as Xterm } from "@xterm/xterm";
import "@xterm/xterm/css/xterm.css";
import { onCleanup, onMount } from "solid-js";

interface Live {
  term: Xterm;
  fit: FitAddon;
  socket: WebSocket;
  el: HTMLDivElement;
}

/** A terminal keeps running while its tab is hidden: the xterm and its socket outlive the component. */
const live = new Map<string, Live>();

function connect(id: string, program: string, project: string): Live {
  const el = document.createElement("div");
  el.className = "xt";
  el.style.height = "100%";
  const term = new Xterm({
    fontFamily: "JetBrains Mono, ui-monospace, monospace",
    fontSize: 12.5,
    lineHeight: 1.44,
    cursorBlink: true,
    allowTransparency: true,
    theme: { background: "#0b0b0d", foreground: "#d4d4d8", cursor: "#fafafa" },
  });
  const fit = new FitAddon();
  term.loadAddon(fit);
  term.open(el);
  const proto = location.protocol === "https:" ? "wss" : "ws";
  const socket = new WebSocket(
    `${proto}://${location.host}/api/terminal?id=${encodeURIComponent(id)}&program=${program}&p=${encodeURIComponent(project)}`,
  );
  socket.binaryType = "arraybuffer";
  const decoder = new TextDecoder();
  socket.onmessage = (e) =>
    term.write(typeof e.data === "string" ? e.data : decoder.decode(e.data, { stream: true }));
  socket.onclose = () => term.write("\r\n\x1b[2m[terminal closed]\x1b[0m\r\n");
  term.onData((d) => socket.readyState === WebSocket.OPEN && socket.send(d));
  term.onResize(
    ({ cols, rows }) => socket.readyState === WebSocket.OPEN && socket.send(`\u0000resize:${cols},${rows}`),
  );
  const made = { term, fit, socket, el };
  live.set(id, made);
  return made;
}

export default function Terminal(props: { id: string; program: string; project: string }) {
  let host!: HTMLDivElement;
  let watch: ResizeObserver | undefined;
  onMount(() => {
    const t = live.get(props.id) ?? connect(props.id, props.program, props.project);
    host.append(t.el);
    watch = new ResizeObserver(() => t.fit.fit());
    watch.observe(host);
    t.fit.fit();
    t.term.focus();
  });
  onCleanup(() => {
    watch?.disconnect();
    live.get(props.id)?.el.remove();
  });
  return <div class="term-x" ref={host} />;
}
