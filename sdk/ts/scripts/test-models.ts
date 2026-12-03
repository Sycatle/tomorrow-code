// Port of opencode-claude-auth/scripts/test-models.ts discovery: `model.list` on tmrw.
import { createTmrw } from "../src/index"

const tmrw = await createTmrw()
try {
  const models = await tmrw.client.model.list()
  console.log(`Found ${models.length} models`)
  for (const model of models) console.log(`  ${model.id}${model.default ? " (default)" : ""}`)
} finally {
  tmrw.close()
}
