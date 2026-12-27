# Assets and bundled components

* **Inter Variable 4.001** by the Inter Project Authors is distributed under the [SIL Open Font License 1.1](assets/fonts/Inter-LICENSE.txt). The font includes its original attribution. See [Inter](https://rsms.me/inter/).
* **Studio icon and pointer artwork** are original Studio assets under the [MIT license](LICENSE). The eleven SVGs in `assets/cursors` cover arrow, hand, text, grab, grabbing, across, upright, rising, falling, cross and barred. System cursor themes are read at runtime and are not redistributed.
* **Click effect and backing tracks** are synthesized by [Studio](src/music.rs) under the MIT license. No third-party samples or recordings are bundled.
* **PipeWire GStreamer plugin** is built from PipeWire 1.6.11 with the included pointer metadata patch. The Flatpak installs the upstream MIT notice from COPYING with the plugin. See [PipeWire](https://gitlab.freedesktop.org/pipewire/pipewire).
* **Recording protocol** and DMA texture integration are included in this repository. Their source notices apply. The test video consists of generated solid colours. The store images show an invented project.

The [Rust dependency notices](packaging/flatpak/RUST-NOTICES.txt) come from the locked dependency graph for x86-64 and AArch64. The Flatpak installs them with the binary. The offline source bundle includes their source and accompanying license files. System libraries and codecs are supplied by the runtime.
