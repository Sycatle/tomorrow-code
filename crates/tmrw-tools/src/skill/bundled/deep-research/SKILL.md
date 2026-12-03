---
name: deep-research
disable-model-invocation: true
description: "Research a question in depth with parallel agents, check what they found, and write a cited report. - Never call it yourself: only a line that the user types starts it."
menu-description: 'Parallel research on a question, verified, with a cited report'
argument-hint: '<question>'
---

# /deep-research - a question researched in parallel

Question: $ARGUMENTS

If the question is empty, ask what to research, and end.

Run the workflow below with the Workflow tool, passing the question as `args.question`. Load the `workflow-authoring` skill first only if you must change the script. When it ends, give the user its report as it is.

```js
export const meta = {
  name: 'deep-research',
  description: 'Research a question with parallel agents, verify the claims, write a cited report',
  phases: ['Plan', 'Research', 'Verify', 'Report'],
}

const plan = await phase('Plan', () => agent({
  label: 'planner',
  prompt: `Break this research question into 3 to 6 independent angles that together cover it. One angle per item, each a precise sub-question.\n\nQuestion: ${args.question}`,
  schema: { type: 'object', properties: { angles: { type: 'array', items: { type: 'string' }, minItems: 1, maxItems: 6 } }, required: ['angles'] },
}))

const findings = await phase('Research', () => parallel(plan.angles.map((angle) => () => agent({
  label: angle.slice(0, 40),
  prompt: `Research this sub-question thoroughly with the search, fetch and read tools: ${angle}\n\nPart of the question: ${args.question}\n\nReply with the findings as claims, each with its source (URL or file:line). Say what you could not establish.`,
}))))

const checked = await phase('Verify', () => agent({
  label: 'verifier',
  prompt: `You did not write these findings. Check the claims that matter most against their sources (re-fetch or re-read them). Drop what a source does not support, flag what conflicts between angles.\n\nQuestion: ${args.question}\n\nFindings:\n\n${findings.join('\n\n---\n\n')}`,
}))

return phase('Report', () => agent({
  label: 'writer',
  prompt: `Write the final report answering the question: ${args.question}\n\nStart with the answer in a few sentences, then the supporting detail, then what remains uncertain. Cite a source for every claim. Use only the verified material below.\n\n${checked}`,
}))
```
