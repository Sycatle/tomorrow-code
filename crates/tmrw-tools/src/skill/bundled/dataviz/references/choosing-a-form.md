# Choosing a form

Pick the form from the data's job, before any color. If the answer is one number, it is not a chart.

| Job | Form | Notes |
|---|---|---|
| One headline number | Stat tile / hero number | No axes, no plot. Add a delta and a unit, optionally a sparkline. |
| Change over time | Line (continuous), columns (one per even step) | Time on x, always. Area only for a part-to-whole total. |
| Compare magnitudes across categories | Horizontal bars, sorted by value | Names read left to right; zero baseline mandatory. |
| Part of a whole | One stacked bar or a share bar | Pies only for 2-3 parts. Fold the tail into "Other". |
| Many series over time | Small multiples (sparks) on one scale | Never more than 8 lines on one plot. |
| Distribution | Histogram or strip of dots | Fixed bin width, labelled. |
| Relationship of two measures | Scatter | Marker >= 8px, 2px surface ring on overlaps. |
| Two measures of different scale | Two charts, small multiples, or indexed to a common base | Never a dual axis. |
| Polarity (above / below a reference) | Diverging bars or heat cells | Two hues, neutral gray midpoint. |
| Status | Chip with icon and label | Never color alone. |

Heuristics:
- One question per chart; the title states the answer or the measure, not the form.
- Fewer than 3 points: write the numbers, no chart.
- A single series needs no legend; the title names it.
- Bars and columns start at zero. Lines may not, but say so on the axis.
- Prefer a table beside the chart when readers will look up exact values.
