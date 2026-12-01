import { env, runDurableObjectAlarm, runInDurableObject, SELF } from "cloudflare:test";
import { describe, expect, it } from "vitest";
import { AUTH_USER_HEADER } from "../../src/env";
import { pendingNudges } from "../../src/device-nudges";
import { decodeDeviceFrame, encodeDeviceFrame } from "../../src/device-room";
import { pendingWebhooks } from "../../src/device-webhooks";
import type { Op } from "../../src/registry-core";

function bearer(user: string, org = "org-1") {
  return { authorization: `Bearer ${user}@${org}` };
}

async function seedAgent(user: string, org: string, agentId: string, deviceId: string, chatId: string, state = "active") {
  const stub = env.REGISTRY_ROOMS.get(env.REGISTRY_ROOMS.idFromName(`reg1/${org}/${user}`));
  const op: Op = {
    kind: "agents",
    id: agentId,
    op: "upsert",
    hlc: `${String(Date.now()).padStart(13, "0")}-000001-${deviceId}`,
    set: {
      name: `Agent ${agentId}`,
      deviceId,
      chatId,
      state,
      createdAt: Date.now()
    }
  };
  const res = await stub.fetch(`https://registry/push?device=${deviceId}`, {
    method: "POST",
    headers: { [AUTH_USER_HEADER]: user },
    body: JSON.stringify({ batch: crypto.randomUUID(), ops: [op] })
  });
  expect(res.status).toBe(200);
}

describe("webhook channels end-to-end on real RegistryRoom + DeviceRoom + R2", () => {
  it("creates, triggers, delivers with ack, rotates, disables, and deletes a webhook channel", async () => {
    const user = `wh-user-${crypto.randomUUID()}`;
    const org = "org-wh";
    const deviceId = `dev-${crypto.randomUUID()}`;
    const agentId = "agent-deploy";
    const chatId = `chat-${crypto.randomUUID()}`;

    await seedAgent(user, org, agentId, deviceId, chatId, "active");

    // 1. Create a channel targeting the seeded agent.
    const createRes = await SELF.fetch("https://edge.test/webhooks", {
      method: "POST",
      headers: { ...bearer(user, org), "content-type": "application/json" },
      body: JSON.stringify({ name: "GitHub Deploys", agentId })
    });
    expect(createRes.status, await createRes.clone().text()).toBe(201);
    const created = (await createRes.json()) as {
      channel: { id: string; name: string; agentId: string; token: string; url: string; enabled: boolean; triggerCount: number };
    };
    expect(created.channel.name).toBe("GitHub Deploys");
    expect(created.channel.agentId).toBe(agentId);
    expect(created.channel.token.startsWith("zwh_")).toBe(true);
    expect(created.channel.url).toBe(`https://edge.test/webhooks/${created.channel.token}`);
    expect(created.channel.enabled).toBe(true);
    expect(created.channel.triggerCount).toBe(0);

    // 2. Connect a host relay with webhookAck=1 on DeviceRoom.
    const deviceRoom = env.DEVICE_ROOMS.get(env.DEVICE_ROOMS.idFromName(`d2/${deviceId}`));
    const wsRes = await deviceRoom.fetch("https://device/ws?role=host&webhookAck=1", {
      headers: { [AUTH_USER_HEADER]: user, upgrade: "websocket" }
    });
    expect(wsRes.status).toBe(101);
    const ws = wsRes.webSocket!;
    ws.accept();
    ws.binaryType = "arraybuffer";

    const received: Array<{
      deliveryId: string;
      channelId: string;
      channelName: string;
      agentId: string;
      method: string;
      contentType?: string;
      headers: Record<string, string>;
      body: string;
    }> = [];
    ws.addEventListener("message", (event) => {
      const frame = decodeDeviceFrame(new Uint8Array(event.data as ArrayBuffer));
      if (frame.header.k === "webhook") {
        received.push(JSON.parse(new TextDecoder().decode(frame.payload)));
      }
    });

    // 3. Fire the public webhook URL (no Authorization bearer).
    const fireRes = await SELF.fetch(created.channel.url, {
      method: "POST",
      headers: {
        "content-type": "application/json",
        "x-github-event": "deployment_status",
        authorization: "Bearer must-not-leak"
      },
      body: JSON.stringify({ env: "production", sha: "abc123" })
    });
    expect(fireRes.status, await fireRes.clone().text()).toBe(202);
    const fireBody = (await fireRes.json()) as {
      ok: boolean;
      deliveryId: string;
      channelId: string;
      agentId: string;
      delivered: boolean;
      queued: boolean;
    };
    expect(fireBody.ok).toBe(true);
    expect(fireBody.channelId).toBe(created.channel.id);
    expect(fireBody.agentId).toBe(agentId);
    expect(fireBody.delivered).toBe(true);

    // Host receives the trigger frame with stripped secret headers.
    await expect.poll(() => received.length).toBe(1);
    expect(received[0].deliveryId).toBe(fireBody.deliveryId);
    expect(received[0].channelName).toBe("GitHub Deploys");
    expect(received[0].headers["x-github-event"]).toBe("deployment_status");
    expect(received[0].headers["authorization"]).toBeUndefined();
    expect(JSON.parse(received[0].body)).toEqual({ env: "production", sha: "abc123" });

    // Unacknowledged trigger replays on alarm, then retires on webhookAck.
    await runDurableObjectAlarm(deviceRoom);
    await expect.poll(() => received.length).toBe(2);
    expect(received[1].deliveryId).toBe(fireBody.deliveryId);

    ws.send(
      encodeDeviceFrame(
        { s: agentId, k: "webhookAck" },
        new TextEncoder().encode(JSON.stringify({ deliveryId: fireBody.deliveryId }))
      )
    );
    await expect
      .poll(() => runInDurableObject(deviceRoom, (_i, state) => pendingWebhooks(state.storage.sql).length))
      .toBe(0);

    // 4. Listing reflects updated triggerCount and lastTriggeredAt.
    const listRes = await SELF.fetch("https://edge.test/webhooks", { headers: bearer(user, org) });
    expect(listRes.status).toBe(200);
    const listed = (await listRes.json()) as { channels: Array<{ id: string; triggerCount: number; lastTriggeredAt: number | null }> };
    expect(listed.channels).toHaveLength(1);
    expect(listed.channels[0].triggerCount).toBe(1);
    expect(listed.channels[0].lastTriggeredAt).not.toBeNull();

    // 5. Disable channel → trigger returns 409 channel_disabled.
    const disableRes = await SELF.fetch(`https://edge.test/webhooks/${created.channel.id}`, {
      method: "PATCH",
      headers: { ...bearer(user, org), "content-type": "application/json" },
      body: JSON.stringify({ enabled: false })
    });
    expect(disableRes.status).toBe(200);
    const disabledFire = await SELF.fetch(created.channel.url, { method: "POST", body: "ignored" });
    expect(disabledFire.status).toBe(409);

    // Re-enable and rotate token: old token 404s, new token works via header endpoint too.
    await SELF.fetch(`https://edge.test/webhooks/${created.channel.id}`, {
      method: "PATCH",
      headers: { ...bearer(user, org), "content-type": "application/json" },
      body: JSON.stringify({ enabled: true })
    });
    const rotateRes = await SELF.fetch(`https://edge.test/webhooks/${created.channel.id}/rotate`, {
      method: "POST",
      headers: bearer(user, org)
    });
    expect(rotateRes.status).toBe(200);
    const rotated = (await rotateRes.json()) as { channel: { token: string; url: string } };
    expect(rotated.channel.token).not.toBe(created.channel.token);

    const oldTokenRes = await SELF.fetch(created.channel.url, { method: "POST", body: "stale" });
    expect(oldTokenRes.status).toBe(404);

    const headerTokenRes = await SELF.fetch("https://edge.test/webhooks/trigger", {
      method: "POST",
      headers: { "x-webhook-token": rotated.channel.token, "content-type": "text/plain" },
      body: "deploy succeeded"
    });
    expect(headerTokenRes.status).toBe(202);
    await expect.poll(() => received.length).toBe(3);
    expect(received[2].body).toBe("deploy succeeded");

    // 6. Delete channel → token immediately 404s.
    const delRes = await SELF.fetch(`https://edge.test/webhooks/${created.channel.id}`, {
      method: "DELETE",
      headers: bearer(user, org)
    });
    expect(delRes.status).toBe(200);
    const afterDel = await SELF.fetch(rotated.channel.url, { method: "POST", body: "gone" });
    expect(afterDel.status).toBe(404);

    ws.close();
  });

  it("queues triggers when the host is offline and rejects oversized payloads or paused agents", async () => {
    const user = `wh-offline-${crypto.randomUUID()}`;
    const org = "org-wh";
    const deviceId = `dev-${crypto.randomUUID()}`;
    const agentId = "agent-sleepy";
    const chatId = `chat-${crypto.randomUUID()}`;

    await seedAgent(user, org, agentId, deviceId, chatId, "active");

    const createRes = await SELF.fetch("https://edge.test/webhooks", {
      method: "POST",
      headers: { ...bearer(user, org), "content-type": "application/json" },
      body: JSON.stringify({ name: "Nightly CI", agentId })
    });
    const { channel } = (await createRes.json()) as { channel: { id: string; url: string } };

    // Oversized body (> 128 KiB) rejected with 413.
    const bigRes = await SELF.fetch(channel.url, {
      method: "POST",
      body: "x".repeat(128 * 1024 + 1)
    });
    expect(bigRes.status).toBe(413);

    // Offline host queues durably in DeviceRoom.
    const queuedRes = await SELF.fetch(channel.url, { method: "POST", body: "wake up" });
    expect(queuedRes.status).toBe(202);
    const queuedBody = (await queuedRes.json()) as { delivered: boolean; queued: boolean; deliveryId: string };
    expect(queuedBody.delivered).toBe(false);
    expect(queuedBody.queued).toBe(true);

    // Host comes online later and immediately gets replayed the queued trigger.
    const deviceRoom = env.DEVICE_ROOMS.get(env.DEVICE_ROOMS.idFromName(`d2/${deviceId}`));
    const wsRes = await deviceRoom.fetch("https://device/ws?role=host&webhookAck=1", {
      headers: { [AUTH_USER_HEADER]: user, upgrade: "websocket" }
    });
    const ws = wsRes.webSocket!;
    ws.accept();
    ws.binaryType = "arraybuffer";
    const replayed: string[] = [];
    ws.addEventListener("message", (event) => {
      const frame = decodeDeviceFrame(new Uint8Array(event.data as ArrayBuffer));
      if (frame.header.k === "webhook") {
        const payload = JSON.parse(new TextDecoder().decode(frame.payload)) as { deliveryId: string; body: string };
        replayed.push(payload.body);
        ws.send(
          encodeDeviceFrame(
            { s: agentId, k: "webhookAck" },
            new TextEncoder().encode(JSON.stringify({ deliveryId: payload.deliveryId }))
          )
        );
      }
    });
    await expect.poll(() => replayed).toEqual(["wake up"]);
    await expect
      .poll(() => runInDurableObject(deviceRoom, (_i, state) => pendingWebhooks(state.storage.sql).length))
      .toBe(0);

    // Paused agent refuses new triggers with 409.
    await seedAgent(user, org, agentId, deviceId, chatId, "paused");
    const pausedRes = await SELF.fetch(channel.url, { method: "POST", body: "while paused" });
    expect(pausedRes.status).toBe(409);

    ws.close();
  });

  it("preserves webhookAck=1 and nudgeAck=1 through the Worker /device/:id/ws route", async () => {
    const user = `wh-worker-${crypto.randomUUID()}`;
    const org = "org-wh";
    const deviceId = `dev-${crypto.randomUUID()}`;
    const agentId = "agent-worker-ws";
    const chatId = `chat-${crypto.randomUUID()}`;

    await seedAgent(user, org, agentId, deviceId, chatId, "active");

    const createRes = await SELF.fetch("https://edge.test/webhooks", {
      method: "POST",
      headers: { ...bearer(user, org), "content-type": "application/json" },
      body: JSON.stringify({ name: "Worker WS Route", agentId })
    });
    expect(createRes.status, await createRes.clone().text()).toBe(201);
    const { channel } = (await createRes.json()) as { channel: { id: string; url: string } };

    // 1. Queue a webhook while the host is offline.
    const queuedRes = await SELF.fetch(channel.url, {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ phase: "queued" })
    });
    expect(queuedRes.status).toBe(202);
    const queuedBody = (await queuedRes.json()) as { delivered: boolean; queued: boolean; deliveryId: string };
    expect(queuedBody.delivered).toBe(false);
    expect(queuedBody.queued).toBe(true);

    // 2. Dial through the Worker /device/:id/ws route as host with webhookAck=1 & nudgeAck=1.
    const wsRes = await SELF.fetch(
      `https://edge.test/device/${deviceId}/ws?role=host&connId=host-conn-1&webhookAck=1&nudgeAck=1`,
      { headers: { ...bearer(user, org), upgrade: "websocket" } }
    );
    expect(wsRes.status).toBe(101);
    const ws = wsRes.webSocket!;
    ws.accept();
    ws.binaryType = "arraybuffer";

    const receivedWebhooks: Array<{ deliveryId: string; body: string }> = [];
    const receivedNudges: Array<{ chatId: string; token: string }> = [];
    ws.addEventListener("message", (event) => {
      const frame = decodeDeviceFrame(new Uint8Array(event.data as ArrayBuffer));
      if (frame.header.k === "webhook") {
        receivedWebhooks.push(JSON.parse(new TextDecoder().decode(frame.payload)));
      } else if (frame.header.k === "nudge") {
        receivedNudges.push(JSON.parse(new TextDecoder().decode(frame.payload)));
      }
    });

    // Queued webhook replays immediately on host join and stays durable until webhookAck.
    const deviceRoom = env.DEVICE_ROOMS.get(env.DEVICE_ROOMS.idFromName(`d2/${deviceId}`));
    await expect.poll(() => receivedWebhooks.length).toBe(1);
    expect(receivedWebhooks[0].deliveryId).toBe(queuedBody.deliveryId);
    expect(JSON.parse(receivedWebhooks[0].body)).toEqual({ phase: "queued" });
    expect(
      await runInDurableObject(deviceRoom, (_i, state) => pendingWebhooks(state.storage.sql).length)
    ).toBe(1);

    ws.send(
      encodeDeviceFrame(
        { s: agentId, k: "webhookAck" },
        new TextEncoder().encode(JSON.stringify({ deliveryId: queuedBody.deliveryId }))
      )
    );
    await expect
      .poll(() => runInDurableObject(deviceRoom, (_i, state) => pendingWebhooks(state.storage.sql).length))
      .toBe(0);

    // 3. Fire a live webhook while the host is connected via the Worker route.
    const liveRes = await SELF.fetch(channel.url, {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ phase: "live" })
    });
    expect(liveRes.status).toBe(202);
    const liveBody = (await liveRes.json()) as { delivered: boolean; queued: boolean; deliveryId: string };
    expect(liveBody.delivered).toBe(true);
    expect(liveBody.queued).toBe(true);

    await expect.poll(() => receivedWebhooks.length).toBe(2);
    expect(receivedWebhooks[1].deliveryId).toBe(liveBody.deliveryId);
    expect(JSON.parse(receivedWebhooks[1].body)).toEqual({ phase: "live" });

    ws.send(
      encodeDeviceFrame(
        { s: agentId, k: "webhookAck" },
        new TextEncoder().encode(JSON.stringify({ deliveryId: liveBody.deliveryId }))
      )
    );
    await expect
      .poll(() => runInDurableObject(deviceRoom, (_i, state) => pendingWebhooks(state.storage.sql).length))
      .toBe(0);

    // 4. Send a nudge via the Worker route: with nudgeAck=1 preserved, the nudge stays
    //    durable (and replays on alarm) instead of being auto-retired as a legacy host.
    const nudgeRes = await SELF.fetch(`https://edge.test/device/${deviceId}/nudge`, {
      method: "POST",
      headers: { ...bearer(user, org), "content-type": "application/json" },
      body: JSON.stringify({ chatId })
    });
    expect(nudgeRes.status).toBe(200);
    await expect.poll(() => receivedNudges.length).toBe(1);
    expect(receivedNudges[0].chatId).toBe(chatId);
    expect(
      await runInDurableObject(deviceRoom, (_i, state) => pendingNudges(state.storage.sql).length)
    ).toBe(1);

    await runDurableObjectAlarm(deviceRoom);
    await expect.poll(() => receivedNudges.length).toBe(2);
    expect(receivedNudges[1]).toEqual(receivedNudges[0]);

    ws.send(
      encodeDeviceFrame(
        { s: chatId, k: "nudgeAck" },
        new TextEncoder().encode(JSON.stringify(receivedNudges[0]))
      )
    );
    await expect
      .poll(() => runInDurableObject(deviceRoom, (_i, state) => pendingNudges(state.storage.sql).length))
      .toBe(0);

    ws.close();
  });
});
