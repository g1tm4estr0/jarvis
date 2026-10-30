// ui/src/client/JarvisClient.js
/**
 * Isolated UI contract. A production backend client implements this interface
 * without coupling view or projection code to HTTP/WebSocket details.
 */
export class JarvisClient {
  subscribe(_listener) { throw new Error('JarvisClient.subscribe must be implemented'); }
  getSnapshot() { throw new Error('JarvisClient.getSnapshot must be implemented'); }
  sendText(_text) { throw new Error('JarvisClient.sendText must be implemented'); }
  cancel() { throw new Error('JarvisClient.cancel must be implemented'); }
  respondApproval(_id, _approved) { throw new Error('JarvisClient.respondApproval must be implemented'); }
  pushToTalk(_pressed) { throw new Error('JarvisClient.pushToTalk must be implemented'); }
  toggleTraining() { throw new Error('JarvisClient.toggleTraining must be implemented'); }
}