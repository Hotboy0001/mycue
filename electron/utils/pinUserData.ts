// Use a dedicated profile directory before any module initializes credentials.
import { app } from 'electron';
import path from 'node:path';

if (app.isPackaged) {
  app.setPath('userData', path.join(app.getPath('appData'), 'MyCue'));
}
