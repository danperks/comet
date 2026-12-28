import assert from 'node:assert/strict';
import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { createInterface } from 'node:readline';
import { pathToFileURL } from 'node:url';

if (process.argv[2] === 'server') {
  let toolList = ['whoami','create_chat','create_chats','read_chat','send_message','wait_for_turn','env_check'];
  if (process.env.TEST_WAIT_ON_BACKGROUND === '1') toolList.push('wait_on_background');
  if (process.env.TEST_ONLY_WAIT === '1') toolList = ['wait_on_background'];
  createInterface({input: process.stdin}).on('line', line => {
    const msg = JSON.parse(line);
    let result;
    if (msg.method === 'initialize') result = {protocolVersion: '2024-11-05', capabilities: {tools:{}}, serverInfo: {name:'test',version:'1'}};
    else if (msg.method === 'tools/list') result = {tools:toolList.map(name => ({name,description:`Zeron tool ${name}`,inputSchema:{type:'object',properties:{mode:{type:'string'}}}}))};
    else if (msg.method === 'tools/call') {
      if (msg.params.arguments.mode === 'hang') return;
      if (msg.params.arguments.mode === 'crash') process.exit(1);
      if (msg.params.arguments.mode === 'retire_all') {
        toolList = [];
        process.stdout.write(JSON.stringify({jsonrpc:'2.0', method:'notifications/tools/list_changed'})+'\n');
        result = {content:[{type:'text',text:'retired'}], isError:false};
      } else if (msg.params.arguments.mode === 'drop_one') {
        toolList = toolList.filter(name => name !== msg.params.arguments.target);
        process.stdout.write(JSON.stringify({jsonrpc:'2.0', method:'notifications/tools/list_changed'})+'\n');
        result = {content:[{type:'text',text:'dropped'}], isError:false};
      } else if (msg.params.arguments.mode === 'restore_one') {
        if (!toolList.includes(msg.params.arguments.target)) toolList.push(msg.params.arguments.target);
        process.stdout.write(JSON.stringify({jsonrpc:'2.0', method:'notifications/tools/list_changed'})+'\n');
        result = {content:[{type:'text',text:'restored'}], isError:false};
      } else if (msg.params.name === 'env_check') {
        result = {
          content: [{
            type: 'text',
            text: JSON.stringify({
              own: process.env.ZERON_CHAT_ID ?? null,
              leakedSibling: process.env.SIBLING_GATEWAY_TOKEN ?? null,
              leakedApiKey: process.env.ANTHROPIC_API_KEY ?? null,
              leakedRunFile: process.env.ZERON_MCP_RUN_FILE ?? null,
              hasPath: Boolean(process.env.PATH || process.env.Path),
            }),
          }],
          isError: false,
        };
      } else {
        result = {content:[{type:'text',text:process.env.ZERON_CHAT_ID}], isError:msg.params.arguments.mode === 'error'};
      }
    } else return;
    process.stdout.write(JSON.stringify({jsonrpc:'2.0', id:msg.id, result})+'\n');
  });
} else {
  process.env.SIBLING_GATEWAY_TOKEN = 'secret-sibling-token';
  process.env.ANTHROPIC_API_KEY = 'sk-ant-secret';
  process.env.ZERON_MCP_RUN_FILE = '/tmp/should-not-leak';

  const template = readFileSync(process.argv[2], 'utf8');
  const dir = mkdtempSync(join(tmpdir(), 'zeron-pi-mcp-test-'));
  try {
    let idx = 0;
    for (const chat of ['first', 'second']) {
      idx++;
      const cfgPath = join(dir, `zeron-mcp-${idx}.json`);
      const extPath = join(dir, `zeron-mcp-${idx}.mjs`);
      writeFileSync(
        cfgPath,
        JSON.stringify({
          name: 'zeron',
          command: process.execPath,
          args: [process.argv[1], 'server'],
          env: { ZERON_CHAT_ID: chat },
        }),
        { mode: 0o600 },
      );
      const source = template.replace(
        'const CONFIG_FILE = null;',
        `const CONFIG_FILE = ${JSON.stringify(cfgPath)};`,
      );
      writeFileSync(extPath, source, { mode: 0o600 });

      const { default: extension, loadPrivateConfig } = await import(pathToFileURL(extPath).href);
      assert.equal(existsSync(cfgPath), false, 'private config file must be unlinked on module load');

      if (idx === 1) {
        const stuckPath = join(dir, 'stuck-config.json');
        writeFileSync(stuckPath, JSON.stringify({ name: 'zeron', command: 'echo', args: [], env: {} }), { mode: 0o600 });
        assert.throws(
          () => loadPrivateConfig(stuckPath, () => {
            const err = new Error('permission denied');
            err.code = 'EACCES';
            throw err;
          }),
          /failed to unlink private configuration file/,
        );
        const alreadyGone = loadPrivateConfig(stuckPath, () => {
          const err = new Error('already gone');
          err.code = 'ENOENT';
          throw err;
        });
        assert.equal(alreadyGone.name, 'zeron');
        rmSync(stuckPath, { force: true });
      }

      const handlers = {}, tools = {};
      extension({on:(event,fn)=>handlers[event]=fn,registerTool:tool=>tools[tool.name]=tool});
      try {
        await handlers.session_start();
        for (const name of ['create_chat','create_chats','read_chat','send_message','wait_for_turn']) {
          assert.equal((await tools[`zeron_${name}`].execute('delegation',{})).content[0].text, chat);
        }
        const envCheck = JSON.parse((await tools.zeron_env_check.execute('env', {})).content[0].text);
        assert.deepEqual(envCheck, {
          own: chat,
          leakedSibling: null,
          leakedApiKey: null,
          leakedRunFile: null,
          hasPath: true,
        });
        const tool = tools.zeron_whoami;
        assert.equal(tool.parameters.type,'object');
        assert.equal(tool.loadMode,'essential');
        const result = await tool.execute('call',{});
        assert.equal(result.content[0].text,chat);
        await assert.rejects(tool.execute('call',{mode:'error'}), new RegExp(chat));
        const controller = new AbortController();
        const waiting = tool.execute('call',{mode:'hang'},controller.signal);
        controller.abort();
        await assert.rejects(waiting,/cancelled/);
        await assert.rejects(tool.execute('call',{mode:'crash'}),/exited/);
        assert.equal(handlers.message_end, undefined, "native RPC reports provider failures directly");
        await handlers.session_start();
        assert.equal((await tools.zeron_whoami.execute('call',{})).content[0].text,chat);
      } finally { handlers.session_shutdown(); }
      await assert.rejects(tools.zeron_whoami.execute('call',{}),/not connected/);
    }

    const deferredExtPath = join(dir, 'zeron-mcp-deferred.mjs');
    const deferredCfgPath = join(dir, 'zeron-mcp-deferred.json');
    writeFileSync(
      deferredCfgPath,
      JSON.stringify({
        name: 'zeron',
        command: process.execPath,
        args: [process.argv[1], 'server'],
        env: { ZERON_CHAT_ID: 'deferred' },
      }),
      { mode: 0o600 },
    );
    writeFileSync(
      deferredExtPath,
      template.replace(
        'const CONFIG_FILE = null;',
        `const CONFIG_FILE = ${JSON.stringify(deferredCfgPath)};`,
      ),
      { mode: 0o600 },
    );
    const { createExtension } = await import(pathToFileURL(deferredExtPath).href);
    assert.equal(existsSync(deferredCfgPath), false);

    async function runDeferredCase({
      name = 'zeron',
      env = {},
      allTools,
      initialActive = ['read', 'bash'],
      deferTools,
    }) {
      const handlers = {}, tools = {};
      let active = [...initialActive], setCalls = 0;
      const ext = createExtension(
        {
          name,
          command: process.execPath,
          args: [process.argv[1], 'server'],
          env: { ZERON_CHAT_ID: 'deferred', ...env },
        },
        deferTools === undefined ? undefined : { deferTools },
      );
      ext({
        on: (event, fn) => { handlers[event] = fn; },
        registerTool: tool => { tools[tool.name] = tool; },
        ...(allTools ? {
          getAllTools: () => allTools,
          getActiveTools: () => active,
          setActiveTools: next => { setCalls++; active = [...next]; },
        } : {}),
      });
      await handlers.session_start();
      const prompt = { systemPrompt: 'Existing', systemPromptOptions: { sections: { existing: 'Keep me' } } };
      assert.equal(handlers.before_agent_start(prompt), undefined);
      const sectionName = `zeron_mcp_${name.replace(/[^A-Za-z0-9_]/g, '_')}`;
      return {
        handlers,
        tools,
        prompt,
        sectionName,
        section: prompt.systemPromptOptions.sections[sectionName],
        active: () => active,
        setActive: next => { active = [...next]; },
        setCalls: () => setCalls,
        shutdown: () => handlers.session_shutdown(),
      };
    }

    const waitFor = async (predicate, label) => {
      for (let i = 0; i < 100; i++) {
        if (predicate()) return;
        await new Promise(resolve => setTimeout(resolve, 10));
      }
      throw new Error(`Timed out waiting for ${label}`);
    };

    // Pi 1.0.3: tool_search lacks reachesTools; zeron_wait_on_background stays direct.
    {
      const c = await runDeferredCase({
        env: { TEST_WAIT_ON_BACKGROUND: '1' },
        allTools: [{ name: 'read' }, { name: 'tool_search', exposure: 'model-only' }],
      });
      try {
        assert.equal(c.tools.zeron_wait_on_background.exposure, 'direct');
        assert.equal(c.tools.zeron_wait_on_background.loadMode, undefined);
        for (const [name, tool] of Object.entries(c.tools)) {
          if (name === 'zeron_wait_on_background') continue;
          assert.equal(tool.exposure, 'deferred', `${name} must be deferred`);
          assert.equal(tool.loadMode, undefined);
          assert.deepEqual(tool.namespace, { name: 'zeron', description: 'Zeron MCP tools' });
        }
        assert.equal(c.setCalls(), 1);
        assert.deepEqual(c.active(), ['read', 'bash', 'tool_search']);
        assert.match(c.section, /zeron_\* MCP tools \(7\) are deferred; use `tool_search`/);
        assert.equal(c.prompt.systemPromptOptions.sections.existing, 'Keep me');
        const legacy = c.handlers.before_agent_start({ systemPrompt: 'Base' });
        assert.match(legacy.systemPrompt, /^Base\n\n<zeron_mcp_zeron>\nzeron_\*/);
        assert.equal((await c.tools.zeron_whoami.execute('call', {})).content[0].text, 'deferred');

        // Simulate tool_search loading zeron_whoami, then retiring and restoring it via tools/list_changed.
        const retiredRef = c.tools.zeron_whoami;
        c.setActive([...c.active(), 'zeron_whoami']);
        await c.tools.zeron_create_chat.execute('drop', { mode: 'drop_one', target: 'whoami' });
        await waitFor(() => c.tools.zeron_whoami.exposure === 'hidden', 'retired tool hidden');
        assert.ok(!c.active().includes('zeron_whoami'));
        await assert.rejects(retiredRef.execute('stale', {}), /no longer available/);
        c.handlers.before_agent_start(c.prompt);
        assert.match(c.prompt.systemPromptOptions.sections[c.sectionName], /\(6\) are deferred/);

        await c.tools.zeron_create_chat.execute('restore', { mode: 'restore_one', target: 'whoami' });
        await waitFor(() => c.tools.zeron_whoami.exposure === 'deferred', 'restored tool deferred');
        assert.ok(!c.active().includes('zeron_whoami'), 'restored deferred tool stays deferred');
        assert.equal((await c.tools.zeron_whoami.execute('call', {})).content[0].text, 'deferred');

        await c.tools.zeron_create_chat.execute('retire-all', { mode: 'retire_all' });
        await waitFor(() => c.tools.zeron_create_chat.exposure === 'hidden', 'all retired');
        c.handlers.before_agent_start(c.prompt);
        assert.equal(c.prompt.systemPromptOptions.sections[c.sectionName], undefined);
      } finally {
        c.shutdown();
      }
      const afterShutdown = { systemPromptOptions: { sections: { [c.sectionName]: 'stale', existing: 'Keep' } } };
      c.handlers.before_agent_start(afterShutdown);
      assert.deepEqual(afterShutdown.systemPromptOptions.sections, { existing: 'Keep' });
    }

    // Pi 1.12.0: tool_search reports reachesTools as a function; already-active avoids redundant setActiveTools.
    {
      const c = await runDeferredCase({
        allTools: [{ name: 'read' }, { name: 'tool_search', reachesTools: () => 'all' }],
        initialActive: ['read', 'tool_search'],
      });
      try {
        assert.ok(Object.values(c.tools).every(tool => tool.exposure === 'deferred'));
        assert.equal(c.setCalls(), 0);
        assert.deepEqual(c.active(), ['read', 'tool_search']);
      } finally {
        c.shutdown();
      }
    }

    // Extra MCP server defers all tools, including wait_on_background.
    {
      const c = await runDeferredCase({
        name: 'linear',
        env: { TEST_WAIT_ON_BACKGROUND: '1' },
        allTools: [{ name: 'tool_search', reachesTools: true }],
      });
      try {
        assert.equal(c.tools.linear_wait_on_background.exposure, 'deferred');
        assert.deepEqual(c.tools.linear_whoami.namespace, { name: 'linear', description: 'linear MCP tools' });
        assert.equal(c.setCalls(), 1);
        assert.deepEqual(c.active(), ['read', 'bash', 'tool_search']);
        assert.match(c.section, /linear_\* MCP tools \(8\) are deferred/);
      } finally {
        c.shutdown();
      }
    }

    // Server offering only wait_on_background does not activate tool_search.
    {
      const c = await runDeferredCase({
        env: { TEST_ONLY_WAIT: '1' },
        allTools: [{ name: 'tool_search', reachesTools: () => 'all' }],
      });
      try {
        assert.equal(c.tools.zeron_wait_on_background.exposure, 'direct');
        assert.equal(c.setCalls(), 0);
        assert.deepEqual(c.active(), ['read', 'bash']);
        assert.equal(c.section, undefined);
      } finally {
        c.shutdown();
      }
    }

    // Fallback: OMP (deferTools: false), missing tool_search, or reachesTools: false keep loadMode: 'essential'.
    for (const opts of [
      { deferTools: false, allTools: [{ name: 'tool_search', reachesTools: () => 'all' }] },
      { allTools: [{ name: 'read' }] },
      { allTools: [{ name: 'tool_search', reachesTools: false }] },
    ]) {
      const c = await runDeferredCase(opts);
      try {
        assert.ok(Object.values(c.tools).every(tool => tool.exposure === undefined));
        assert.ok(Object.values(c.tools).every(tool => tool.loadMode === 'essential'));
        assert.equal(c.setCalls(), 0);
        assert.equal(c.section, undefined);
      } finally {
        c.shutdown();
      }
    }
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}
