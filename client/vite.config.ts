import { defineConfig } from 'vite'
import vue from '@vitejs/plugin-vue'

// 端口写死 5173 且 strictPort：tauri.conf.json 的 devUrl 指向它，
// 端口被占用时 Vite 若自动换端口，tauri dev 会打开一个永远空白的窗口。
export default defineConfig({
  plugins: [vue()],
  clearScreen: false,
  server: {
    host: '127.0.0.1',
    port: 5173,
    strictPort: true,
  },
  build: {
    // 产物只给 WebView2 用，不需要照顾老浏览器；target 抬高可少打 polyfill。
    target: 'chrome110',
    outDir: 'dist',
    emptyOutDir: true,
    sourcemap: false,
  },
})
