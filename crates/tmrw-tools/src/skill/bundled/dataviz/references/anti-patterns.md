# Anti-patterns

If a chart matches an entry, it is wrong.

1. **Dual axis**: two y-scales on one plot. Split into two charts, small multiples, or index both to 100.
2. **Rainbow or cycled hues**: categorical hues are assigned in fixed order; a 9th series folds into "Other".
3. **Color by rank**: a filter that changes the series count repaints the survivors. Color follows the entity.
4. **Hue at the diverging midpoint**: the midpoint is neutral gray.
5. **Status colors reused as series colors**: good, warning, serious and critical are reserved and ship with icon and label.
6. **Color-only identity**: no legend, no direct label, no texture.
7. **Colored text**: values and labels in the series color. Use ink tokens.
8. **Number on every point**: label the last value and the extremes only.
9. **Truncated bars**: bars and columns start at zero.
10. **3D, gradients, shadows on marks**: decoration without data.
11. **Heavy grid and boxes**: grid and axes are recessive; no chart border inside a card.
12. **Pie with more than 3 parts**, or donut with the total hidden.
13. **Dark mode by inversion**: dark mode is its own selection of steps, validated on the dark surface.
14. **Unvalidated palette**: run `scripts/validate_palette.js` before shipping.
15. **No hover layer** on an HTML or SVG chart, or hit targets the size of the mark.
16. **Legend for a single series**, or a title that only names the form ("Bar chart of sales").
17. **Unrendered output**: the validator checks color, not layout; screenshot and look for collisions and overflow.
