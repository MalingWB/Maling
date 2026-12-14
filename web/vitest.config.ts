import { configDefaults, defineConfig } from 'vitest/config';
import path from 'node:path';
import { identitySensitiveDependencies } from './config/identity-sensitive-dependencies';
import { releaseNotesPlugin } from './config/release-notes-plugin';

const logicTests = 'web/tests/logic/**/*.test.{ts,tsx}';

export default defineConfig({
  plugins: [releaseNotesPlugin(path.resolve(__dirname, '..'))],
  resolve: {
    dedupe: [...identitySensitiveDependencies],
    alias: {
      '@': path.resolve(__dirname, 'src'),
    },
  },
  test: {
    environment: 'node',
    projects: [
      {
        extends: true,
        test: { name: 'logic', include: [logicTests] },
      },
      {
        extends: true,
        test: {
          name: 'application',
          include: ['web/tests/**/*.test.{ts,tsx}'],
          exclude: [...configDefaults.exclude, logicTests],
          setupFiles: ['web/tests/setup-i18n.ts'],
        },
      },
    ],
    server: {
      deps: {
        inline: ['@atomic-editor/editor', '@codemirror/lang-markdown', /^@codemirror\//, /^@lezer\//],
      },
    },
  },
});
