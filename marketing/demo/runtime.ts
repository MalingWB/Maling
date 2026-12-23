import { createDemoApi } from './api';
import { perfConfigFromHash } from './perfBoard';
import { installPerfProbe } from './perfProbe';

let storage: Storage | undefined;
try { storage = window.localStorage; } catch { /* Browser storage is optional. */ }
const demo = createDemoApi(storage);
// `#remote-tasks?perf=5000` answers the remote-task reads from the synthetic
// dataset and exposes window.__gbPerf; any other URL keeps the plain demo.
const perf = perfConfigFromHash(location.hash);
export const browserApi = perf ? installPerfProbe(demo, perf) : demo;
export const desktopApi = browserApi;
