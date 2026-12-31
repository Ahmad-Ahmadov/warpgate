import { vitePreprocess } from '@sveltejs/vite-plugin-svelte'

/** @type {import('@sveltejs/kit').Config} */
const config = {
    compilerOptions: {
        dev: true,
    },
    // `script` transpiles TypeScript that Svelte cannot strip by itself, such
    // as enums and constructor parameter properties
    preprocess: vitePreprocess({ script: true }),
    vitePlugin: {
        prebundleSvelteLibraries: true,
    },
}

export default config
