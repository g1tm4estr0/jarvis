// ui/src/client/createJarvisClient.js
import { HttpJarvisClient } from './HttpJarvisClient.js';
import { MockJarvisClient } from './MockJarvisClient.js';

/**
 * По умолчанию возвращает боевой HttpJarvisClient (127.0.0.1:8765).
 * Демо-клиент MockJarvisClient включается только при явном ?mock=1 в адресной строке.
 */
export function createJarvisClient() {
  const params = new URLSearchParams(window.location.search);
  if (params.get('mock') === '1') {
    return new MockJarvisClient();
  }
  return new HttpJarvisClient();
}