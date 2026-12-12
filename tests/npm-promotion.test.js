import { describe, expect, test } from '@jest/globals';
import {
  classify,
  fetchRegistryState,
  parseStrictSemver,
  waitForPromotion
} from '../scripts/release/npm-promotion.mjs';

const listed = ['6.2.0', '6.2.1'];

describe('classify', () => {
  test.each([
    ['promote when latest is this 6.x release and it is listed', '6.2.1', '6.2.1', listed, 'promote'],
    ['wait while latest is still the previous release', '6.2.1', '6.2.0', listed, 'pending'],
    ['wait while latest matches but versions has not listed it', '6.2.1', '6.2.1', ['6.2.0'], 'pending'],
    ['skip at once when a 7.x owns latest', '6.2.1', '7.2.4', [...listed, '7.2.4'], 'skip'],
    ['skip at once when a newer 6.x owns latest', '6.2.1', '6.3.0', [...listed, '6.3.0'], 'skip'],
    ['skip a non-6 release', '7.0.0', '7.0.0', ['7.0.0'], 'skip'],
    ['skip a prerelease', '6.3.0-rc.1', '6.2.1', listed, 'skip']
  ])('%s', (_label, version, latest, versions, decision) => {
    expect(classify({ version, latest, versions }).decision).toBe(decision);
  });

  test('compares numerically, not lexically', () => {
    expect(classify({ version: '6.10.0', latest: '6.9.0', versions: ['6.9.0', '6.10.0'] }).decision).toBe('pending');
    expect(classify({ version: '6.9.0', latest: '6.10.0', versions: ['6.9.0', '6.10.0'] }).decision).toBe('skip');
  });

  test('rejects non-X.Y.Z strings', () => {
    expect(parseStrictSemver('6.2')).toBeNull();
    expect(parseStrictSemver('06.2.1')).toBeNull();
    expect(parseStrictSemver(undefined)).toBeNull();
  });
});

describe('waitForPromotion', () => {
  function clock() {
    let time = 0;
    const sleeps = [];
    return {
      sleeps,
      now: () => time,
      sleep: async (ms) => {
        sleeps.push(ms);
        time += ms;
      }
    };
  }

  test('keeps polling at the interval until npm catches up', async () => {
    const c = clock();
    const answers = [
      { latest: '6.2.0', versions: ['6.2.0'] },
      { latest: '6.2.0', versions: ['6.2.0', '6.2.1'] },
      { latest: '6.2.1', versions: listed }
    ];
    let reads = 0;
    const result = await waitForPromotion({
      version: '6.2.1',
      timeoutMs: 900_000,
      intervalMs: 20_000,
      read: async () => answers[reads++],
      ...c
    });
    expect(result).toMatchObject({ decision: 'promote', polls: 3 });
    expect(c.sleeps).toEqual([20_000, 20_000]);
  });

  test('stops at once for another major without sleeping', async () => {
    const c = clock();
    const result = await waitForPromotion({
      version: '6.2.1',
      timeoutMs: 900_000,
      intervalMs: 20_000,
      read: async () => ({ latest: '7.2.4', versions: ['7.2.4', '6.2.1'] }),
      ...c
    });
    expect(result).toMatchObject({ decision: 'skip', polls: 1 });
    expect(c.sleeps).toEqual([]);
  });

  test('times out when npm never catches up, including through registry errors', async () => {
    const c = clock();
    let reads = 0;
    const result = await waitForPromotion({
      version: '6.2.1',
      timeoutMs: 100_000,
      intervalMs: 20_000,
      read: async () => {
        reads += 1;
        if (reads % 2) throw new Error('registry answered HTTP 503');
        return { latest: '6.2.0', versions: ['6.2.0'] };
      },
      ...c
    });
    expect(result.decision).toBe('timeout');
    expect(c.sleeps.reduce((a, b) => a + b, 0)).toBeLessThanOrEqual(100_000);
    expect(reads).toBe(6);
  });
});

describe('fetchRegistryState', () => {
  test('reads dist-tags.latest and the version list', async () => {
    const state = await fetchRegistryState(async () => ({
      ok: true,
      json: async () => ({ 'dist-tags': { latest: '6.2.1', next: '7.2.4' }, versions: { '6.2.0': {}, '6.2.1': {} } })
    }));
    expect(state).toEqual({ latest: '6.2.1', versions: ['6.2.0', '6.2.1'] });
  });

  test('fails on an HTTP error and on a document without latest', async () => {
    await expect(fetchRegistryState(async () => ({ ok: false, status: 502 }))).rejects.toThrow(/HTTP 502/);
    await expect(
      fetchRegistryState(async () => ({ ok: true, json: async () => ({ 'dist-tags': {} }) }))
    ).rejects.toThrow(/dist-tags\.latest/);
  });
});
