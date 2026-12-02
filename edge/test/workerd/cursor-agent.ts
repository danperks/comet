/** An upstream /v1 agent as the fake serves it (no imports: usable from tests running inside workerd). */
export const iso = (ms: number): string => new Date(ms).toISOString();

export const makeAgent = (id: string, overrides: Record<string, unknown> = {}): Record<string, unknown> => ({
  id,
  name: `Agent ${id}`,
  status: "ACTIVE",
  env: { type: "cloud" },
  url: `https://cursor.com/agents/${id}`,
  createdAt: iso(1_700_000_000_000),
  updatedAt: iso(1_700_000_100_000),
  latestRunId: `run-${id}`,
  ...overrides
});

