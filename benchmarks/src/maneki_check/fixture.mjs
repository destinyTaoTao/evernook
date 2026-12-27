// Test-only HTTP peer. It must not access any existing Runtime or credentials.
import { strict as assert } from 'node:assert';
import { createHash, createHmac } from 'node:crypto';
import { createServer } from 'node:http';
import { realpathSync } from 'node:fs';
import { join } from 'node:path';

export async function startRuntime({configDir, port, notifier}) {
  assert.equal(configDir, join(process.cwd(), 'runtime'));
  assert.equal(port, 0);
  assert.equal((await notifier.notify()).status, 'accepted');
  for (const key of ['DEEPSEEK_API_KEY', 'EVERNOOK_TOKEN', 'EVERNOOK_MANEKI_TOKEN_FILE', 'NODE_OPTIONS']) {
    assert.equal(process.env[key], undefined);
  }
  for (const key of ['HOME', 'USERPROFILE', 'APPDATA', 'LOCALAPPDATA', 'TEMP', 'TMP', 'TMPDIR']) {
    assert.equal(realpathSync(process.env[key]), realpathSync(process.cwd()));
  }
  const mode = 'FIXTURE_MODE';
  const clientId = 'client-123456789abc', instanceId = 'rt-123456789abc';
  const token = 's'.repeat(40), rootToken = 'temporary-fixture';
  let paired = false, show, connection, count = 0;
  const server = createServer(async (req, res) => {
    function reply(code, data) {
      const body = JSON.stringify(data);
      res.writeHead(code, {'content-type':'application/json','content-length':Buffer.byteLength(body)});
      res.end(body);
    }
    const chunks = [];
    for await (const chunk of req) chunks.push(chunk);
    if (req.url === '/v1/pair') {
      assert.equal(req.method, 'POST');
      assert.equal(req.headers.authorization, 'Bearer ' + rootToken);
      assert.deepEqual(JSON.parse(Buffer.concat(chunks)), {name:'evernook-fixture', scopes:'express'});
      assert(!paired);
      paired = true;
      return reply(200, {clientId, token, scopes:mode === 'extra' ? ['express','remind'] : ['express']});
    }
    assert(paired && mode !== 'extra');
    if (req.url === '/v1/health') {
      assert.equal(req.method, 'GET');
      assert.equal(req.headers.authorization, undefined);
      assert.equal(req.headers['x-maneki-client-id'], clientId);
      const challenge = req.headers['x-maneki-challenge'];
      assert.equal(challenge.length, 43);
      connection = req.socket;
      const key = createHash('sha256').update(token).digest();
      const source = ['maneki-client-proof-v2', clientId, challenge, instanceId, server.address().port];
      const clientProof = createHmac('sha256', key).update(JSON.stringify(source)).digest('hex');
      return reply(200, {status:'ok', protocolVersion:2, instanceId, clientProof});
    }
    assert.equal(req.url, '/v1/expressions/say');
    assert.equal(req.socket, connection);
    assert.equal(req.method, 'POST');
    assert.equal(req.headers.authorization, 'Bearer ' + token);
    const payload = JSON.parse(Buffer.concat(chunks));
    assert.deepEqual(Object.keys(payload), ['text']);
    count++;
    show({kind:'expression.say', payload});
    if (mode === 'duplicate') show({kind:'expression.say', payload});
    reply(202, {accepted:true});
  });
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
  return {
    rootToken, instanceId, port:server.address().port,
    feed:{subscribe(fn){show=fn;}},
    async stop() {
      await new Promise(resolve => { server.close(resolve); server.closeAllConnections(); });
      assert(paired && count === (mode === 'extra' ? 0 : 1));
    }
  };
}
