Judge each file on these categories, and say for each finding the file, the line, and a concrete fix:

1. Size: files and sections that cost tokens on every turn for little value; what belongs in a skill, a rule scoped by path, or a doc read on demand.
2. Redundancy: the same rule said twice, in one file or across files and levels; rules that restate what the code or the model's defaults already do.
3. Contradictions: instructions that disagree with each other, or with an import.
4. Vagueness: rules the model cannot apply or check ("write clean code"); rules without the reason or the command.
5. Staleness: paths, commands, tools or names that no longer exist; imports that do not resolve (see the measured facts).
6. Placement: what is in the wrong file or level (personal in the project, project in the user's), and what is derivable from the code.
7. Structure: headings, ordering, emphasis (shouting, nesting) that hides the rules that matter.

Start with a verdict in one sentence, then the findings from the most to the least costly. Propose edits; make none.
