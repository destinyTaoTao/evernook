// Only this throwaway Runtime owns the pairing authority. Export the
// express client fields explicitly, never the Runtime's admin token.
import { writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { pathToFileURL } from 'node:url';

const signal = name => process.stdout.write('\nevernook-check:' + name + '\n');
const { startRuntime } = await import(pathToFileURL(process.argv[1]).href);
const rt = await startRuntime({
  configDir: join(process.cwd(), 'runtime'), port: 0,
  notifier: { notify: async () => ({ status: 'accepted' }) }
});
try {
  if (!Number.isInteger(rt.port) || rt.port < 1 || rt.port > 65535 || rt.port === 18100 ||
      typeof rt.rootToken !== 'string' || !rt.rootToken || !rt.instanceId) throw Error('invalid runtime');
  const baseUrl = 'http://127.0.0.1:' + rt.port;
  const response = await fetch(baseUrl + '/v1/pair', {
    method: 'POST', redirect: 'error', signal: AbortSignal.timeout(5000),
    headers: { authorization: 'Bearer ' + rt.rootToken, 'content-type': 'application/json' },
    body: JSON.stringify({ name: 'evernook-fixture', scopes: 'express' })
  });
  if (response.status !== 200) throw Error('pairing failed');
  const { clientId, scopes, token } = await response.json();
  if (!Array.isArray(scopes) || scopes.length !== 1 || scopes[0] !== 'express' ||
      !token || token === rt.rootToken || !clientId) {
    signal('scope');
    throw Error('expected an express-only credential');
  }
  await writeFile('express.json', JSON.stringify({
    clientId, instanceId: rt.instanceId, baseUrl, scopes, token
  }), {flag:'wx', mode:0o600});
  const events = [];
  rt.feed.subscribe(event => {
    if (event.kind === 'expression.say') events.push(event.payload.text);
  });
  signal('ready');
  // The parent closes its private pipe after the original and replay finish.
  for await (const data of process.stdin) {
    if (data.length) throw Error('unexpected input');
  }
  await new Promise(resolve => setImmediate(resolve));
  if (events.length !== 1 || events[0] !== 'hello world ' + '🌲'.repeat(73) + '…' ||
      events[0].length > 160) {
    signal('event');
    throw Error('unexpected display event');
  }
} finally {
  await rt.stop();
}
signal('stopped');
