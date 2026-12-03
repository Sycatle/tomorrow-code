# Components

Each piece is plain HTML and CSS (or inline SVG), themed through custom properties, so it follows light and dark.

- **Chart frame**: `figure` with `figcaption` as title, a subtitle for the unit and period, the plot, then a source line. Surface from the `--surface` token, 12px radius, 16px padding.
- **Legend**: a row of `button`s, each a 10px swatch plus the series name in secondary ink; clicking toggles the series (and `aria-pressed`). Colors stay with the entity when one is hidden.
- **Axis**: SVG `line` and `text` in muted ink; x labels thinned so they never collide.
- **Tooltip**: absolutely positioned card on the surface-raised token; date or category first, then one row per series (swatch, name, value, tabular figures). Follows the pointer on bars, snaps to the nearest x on lines.
- **Crosshair**: a 1px vertical line at the snapped x plus a ring on each series point.
- **Stat tile**: label, hero number, delta chip, optional sparkline.
- **Status chip**: icon, label, status color as tint of the background; text stays in ink.
- **Filter row**: one row above the charts; segmented control for time range, select for a dimension.
- **Data table**: a `table` toggled by a "View as table" button, same rows as the chart, sortable headers.
- **Texture**: a 45 degree / 135 degree hatch pattern (`<pattern>`) for the CVD, print or forced-colors case.
