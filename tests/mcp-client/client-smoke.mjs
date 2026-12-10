import assert from 'node:assert/strict';
import { Client, StreamableHTTPClientTransport } from '@modelcontextprotocol/client';

const endpoint = process.argv[2];
assert.ok(endpoint && new URL(endpoint).hostname === '127.0.0.1', 'requires isolated loopback test server');
const outcomes = [];
for (const [name, mode, expectedEra] of [
  ['legacy', 'legacy', 'legacy'],
  ['auto', 'auto', 'modern'],
  ['pinned', { pin: '2026-07-28' }, 'modern'],
]) {
  const client = new Client(
    { name: 'moondesk-compatibility-test', version: '1.0.0' },
    { versionNegotiation: { mode } },
  );
  try {
    await client.connect(new StreamableHTTPClientTransport(new URL(endpoint)));
    assert.equal(client.getProtocolEra(), expectedEra);
    const catalog = await client.listTools();
    assert.ok(catalog.tools.some((tool) => tool.name === 'read'), 'computer catalog must be usable');
    for (let iteration = 0; iteration < 3; iteration += 1) {
      const result = await client.callTool({ name: 'read', arguments: { path: 'fixture.txt' } });
      assert.notEqual(result.isError, true);
      assert.equal(result.structuredContent?.text, 'café 界');
    }
    // A normal tool-domain error must still be a valid MCP result for the SDK.
    const missing = await client.callTool({ name: 'read', arguments: { path: 'missing.txt' } });
    assert.equal(missing.isError, true);
    outcomes.push({ client: name, era: client.getProtocolEra(), tools: catalog.tools.length });
  } finally {
    await client.close();
  }
}
console.log(JSON.stringify({ clients: outcomes }));
