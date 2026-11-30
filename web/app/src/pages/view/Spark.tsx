/** Sparkline: a polyline and the last point. */
export function Spark(props: { values: number[]; w?: number; h?: number; label: string }) {
  const w = () => props.w ?? 64;
  const h = () => props.h ?? 20;
  const pts = () => {
    const max = Math.max(...props.values, 1);
    const n = Math.max(props.values.length - 1, 1);
    return props.values.map((v, i) => [(i / n) * w(), h() - (v / max) * (h() - 2) - 1] as const);
  };
  const last = () => pts()[pts().length - 1] ?? [0, 0];
  return (
    <svg class="spark" viewBox={`0 0 ${w()} ${h()}`} role="img" aria-label={props.label}>
      <polyline
        points={pts()
          .map(([x, y]) => `${x.toFixed(1)},${y.toFixed(1)}`)
          .join(" ")}
      />
      <circle cx={last()[0].toFixed(1)} cy={last()[1].toFixed(1)} r="1.8" />
    </svg>
  );
}
