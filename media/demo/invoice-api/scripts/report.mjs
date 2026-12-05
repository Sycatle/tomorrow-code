// The test report, short: one line when everything passes, one line per failure otherwise.
export default async function* report(source) {
  let passed = 0;
  const failures = [];
  for await (const event of source) {
    if (event.type === "test:pass") passed++;
    if (event.type === "test:fail") {
      const error = event.data.details.error.cause ?? event.data.details.error;
      const reason = error.message.split("\n").filter(Boolean).pop().trim();
      failures.push(`✖ ${event.data.name}: ${reason}`);
    }
  }
  if (failures.length === 0) yield `✔ ${passed} tests passed\n`;
  else yield `${failures.join("\n")} · ${passed} passed, ${failures.length} failed\n`;
}
