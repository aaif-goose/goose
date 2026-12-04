import { EventEmitter } from 'node:events';
import { expect, it, vi } from 'vitest';

it('cleans up only its own IPC subscription, including across repeated mounts', async () => {
  const ipcRenderer = new EventEmitter();
  const exposeInMainWorld = vi.fn();
  vi.doMock('electron', () => ({
    default: {},
    contextBridge: { exposeInMainWorld },
    ipcRenderer,
    webUtils: {},
  }));

  await import('./preload');
  const electron = exposeInMainWorld.mock.calls.find(
    ([name]) => name === 'electron'
  )?.[1] as typeof window.electron;

  const callback = vi.fn();
  const channel = 'set-view';
  const unsubscribe = electron.on(channel, callback);
  for (let i = 0; i < 15; i++) {
    const unsubscribeRemount = electron.on(channel, callback);
    expect(ipcRenderer.listenerCount(channel)).toBe(2);
    unsubscribeRemount();
    unsubscribeRemount();
    expect(ipcRenderer.listenerCount(channel)).toBe(1);
  }

  const event = {};
  ipcRenderer.emit(channel, event, 'settings', 'extensions');
  expect(callback).toHaveBeenCalledExactlyOnceWith(event, 'settings', 'extensions');

  unsubscribe();
  expect(ipcRenderer.listenerCount(channel)).toBe(0);
});
