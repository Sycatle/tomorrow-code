# Marks and anatomy

## Mark specs
- Lines 2px, round joins. Markers >= 8px, with a 2px surface ring where marks overlap.
- Bars and columns thin (gap >= 40% of the mark), 4px rounded data-end, square at the baseline.
- Segments of a stack and adjacent bars are separated by a 2px surface gap, never a border.
- Area fills at 15-25% opacity under a full-strength line.
- Grid and axes recessive: 1px, muted ink at low contrast; no vertical grid on bar charts.

## Labels
- Text wears text tokens (primary, secondary, muted), never the series color; a colored mark beside the text carries identity.
- Two or more series: a legend is always present, and with 4 or fewer series they are also direct-labeled at the line end.
- Never a number on every point: label the last value, the extremes, and what the reader must compare.
- Axis ticks: 3-6 per axis, rounded values, units once (in the axis title or the first tick).

## Figures
- The tall segmented bar (one bar split into proportional segments) replaces name labels with a legend: segment names do not fit, so keep the legend and print values inside segments large enough to hold them.
- Numbers use tabular figures and a thousands separator; percentages carry no more than one decimal.

## Hero number
- One value in large type, its label above in muted ink, its delta below with an arrow icon plus sign (never color alone).
- Optional sparkline of the last N points, no axes, 2px line, last point marked.
