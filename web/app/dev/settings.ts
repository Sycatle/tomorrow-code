import { readFileSync } from "node:fs";
import type { Control } from "../src/gen/Control.ts";
import type { ScopeInfo } from "../src/gen/ScopeInfo.ts";
import type { Setting } from "../src/gen/Setting.ts";
import type { SettingsDoc } from "../src/gen/SettingsDoc.ts";
import type { SettingValue } from "../src/gen/SettingValue.ts";
import type { Snapshot } from "../src/gen/Snapshot.ts";

interface SchemaItem {
  key: string;
  label: string;
  hint: string;
  type: Control["kind"];
  options: string[];
  mono: boolean;
  min: number | null;
  max: number | null;
  step: number | null;
  unit: string | null;
  auto: number | null;
  wide: boolean;
  scopes: string[];
  default: string | number | boolean | string[];
  link: string | null;
}
interface SchemaSection {
  id: string;
  icon: string;
  name: string;
  desc: string;
  items: SchemaItem[];
}

const schema = JSON.parse(
  readFileSync(new URL("./fixtures/settings-schema.json", import.meta.url), "utf8"),
) as SchemaSection[];

// Values set per scope; everything else is inherited (global → project → objective).
const overrides: Record<string, Record<string, SettingValue>> = {
  global: {},
  "tomorrow-code": {
    max: { t: "number", v: 3 },
    automerge: { t: "bool", v: true },
    level: { t: "text", v: "Autonome" },
    mine: {
      t: "list",
      v: [
        "fusion dans main",
        "nouvelle dépendance",
        "réseau hors liste",
        "secrets",
        "push --force",
        "base de perf",
      ],
    },
  },
  "sycode-v1": {
    max: { t: "number", v: 1 },
    order: { t: "list", v: ["pro"] },
    level: { t: "text", v: "Prudent" },
    mine: { t: "list", v: ["fusion dans main", "nouvelle dépendance", "secrets", "Stripe en production"] },
  },
  "lowpoly-engine": { model: { t: "text", v: "sonnet-5.5" }, host: { t: "text", v: "build-host" } },
  "o:t2": { max: { t: "number", v: 3 }, order: { t: "list", v: ["pro", "gemini", "perso"] } },
  "o:t6": {
    autoWhen: { t: "text", v: "la nuit" },
    order: { t: "list", v: ["openai-api"] },
    max: { t: "number", v: 2 },
  },
};

const short = (name: string) => name.split(" :")[0]?.split(" (")[0] ?? name;

function scopes(s: Snapshot): ScopeInfo[] {
  const list: ScopeInfo[] = [
    { id: "global", label: "Global", parent: null, file: "~/.config/tmrw/config.toml", modified: 0 },
  ];
  for (const p of s.projects) {
    list.push({ id: p.id, label: p.id, parent: "global", file: `${p.path}/.tmrw/config.toml`, modified: 0 });
    for (const o of s.objectives.filter((x) => x.project === p.id))
      list.push({
        id: `o:${o.id}`,
        label: `  ${p.id} › ${short(o.name)}`,
        parent: p.id,
        file: `${p.path}/.tmrw/config.toml [objectif.${o.id}]`,
        modified: 0,
      });
  }
  for (const sc of list) sc.modified = Object.keys(overrides[sc.id] ?? {}).length;
  return list;
}

const kindOf = (id: string) => (id === "global" ? "global" : id.startsWith("o:") ? "objective" : "project");

function toValue(v: SchemaItem["default"]): SettingValue {
  if (Array.isArray(v)) return { t: "list", v };
  if (typeof v === "boolean") return { t: "bool", v };
  if (typeof v === "number") return { t: "number", v };
  if (v === "auto") return { t: "auto" };
  return { t: "text", v: String(v) };
}

function tomlValue(v: SettingValue): string {
  switch (v.t) {
    case "list":
      return `[${v.v.map((x) => `"${x}"`).join(", ")}]`;
    case "text":
      return `"${v.v}"`;
    case "bool":
      return String(v.v);
    case "number":
      return String(v.v);
    case "auto":
      return '"auto"';
  }
}

export function settingsDoc(snapshot: Snapshot, scopeId: string): SettingsDoc {
  const all = scopes(snapshot);
  const byId = new Map(all.map((s) => [s.id, s]));
  const scope = byId.get(scopeId) ?? (all[0] as ScopeInfo);
  const chain: string[] = [];
  for (let c: ScopeInfo | undefined = scope; c; c = c.parent ? byId.get(c.parent) : undefined)
    chain.push(c.id);
  const projectId = scope.id.startsWith("o:") ? scope.parent : scope.id === "global" ? null : scope.id;
  const project = snapshot.projects.find((p) => p.id === projectId);
  const needsSource = project && project.ticket_source === "none" ? project.id : null;

  const sections = schema
    .filter((sec) => !(needsSource && sec.id === "pilote"))
    .map((sec) => ({
      id: sec.id,
      icon: sec.icon,
      name: sec.name,
      desc: sec.desc,
      items: sec.items
        .filter((it) => it.scopes.length === 0 || it.scopes.includes(kindOf(scope.id)))
        .filter(
          (it) => !(needsSource && (it.key === "max" || it.key === "maxGlobal") && scope.id.startsWith("o:")),
        )
        .map((it): Setting => {
          let from = "default";
          let value = toValue(it.default);
          for (const c of chain) {
            const o = overrides[c]?.[it.key];
            if (o) {
              value = o;
              from = c;
              break;
            }
          }
          return {
            key: it.key,
            label: it.label,
            hint: it.hint,
            value,
            from,
            modified: from === scope.id,
            wide: it.wide,
            control: {
              kind: it.type,
              options: it.options,
              mono: it.mono,
              min: it.min,
              max: it.max,
              step: it.step,
              unit: it.unit,
              auto: it.auto,
              link: it.link,
            },
          };
        }),
    }))
    .filter((sec) => sec.items.length > 0);

  const own = overrides[scope.id] ?? {};
  const toml =
    Object.entries(own)
      .map(([k, v]) => `${k} = ${tomlValue(v)}`)
      .join("\n") || "# Rien de modifié ici : tout est hérité.";
  return { scope, scopes: all, sections, toml, needs_ticket_source: needsSource };
}

export function setSetting(scope: string, key: string, value: SettingValue | null): void {
  const o = (overrides[scope] ??= {});
  if (value === null) delete o[key];
  else o[key] = value;
}
