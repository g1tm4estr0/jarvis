// ui/src/assistantStore.js
import { createJarvisClient } from './client/createJarvisClient.js';

/** Runtime state boundary: views subscribe here and never read a client directly. */
export function createAssistantStore(client = createJarvisClient()) {
  let snapshot = client.getSnapshot();
  const listeners = new Set();
  client.subscribe((next) => {
    snapshot = next;
    listeners.forEach((listener) => listener(snapshot));
  });
  return {
    getSnapshot: () => snapshot,
    subscribe(listener) {
      listeners.add(listener);
      listener(snapshot);
      return () => listeners.delete(listener);
    },
    sendText: (text) => client.sendText(text),
    cancel: () => client.cancel(),
    respondApproval: (id, approved) => client.respondApproval(id, approved),
    pushToTalk: (pressed) => client.pushToTalk(pressed),
    toggleTraining: () => client.toggleTraining?.(),
    setManualState: (state, signal) => client.setManualState(state, signal),
    clearManualState: () => client.clearManualState(),
    setMockState: (patch) => client.setState?.(patch),
    destroy: () => { client.destroy?.(); listeners.clear(); },
  };
}