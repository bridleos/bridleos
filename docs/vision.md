# Bridle — Original Vision & Notes

*Captured from the initial project outline.*

An intelligent application that adapts to the user and to each project.

I'm envisioning something similar to a DeepSeek coding harness, but much more than a coding harness. The DeepSeek harness is based on the Cordis microkernel system where everything is a plugin. This application would be able to adapt to the user's needs in general and per project by adding or mutating plugins as needed. One project may be well suited to a command-line interface, another to a TUI, and another may want a full desktop GUI.

## Example Projects
- **Music text repository**: In the repository where I have all my music as text files, it would be good to have a song-to-HTML plugin, a text editor window, and skills—maybe even specialized plugins dedicated to music.
- **Web server API project**: It would function more like a coding harness, while also allowing the user to open and edit documents, view files, and run processes like a development server.
- **Godot game project**: It would need to run the Godot engine and interact with it, install plugins, and maybe do sound-effect or image generation.

## General Adaptive Elements
- Adapting to user rhythm and style in interacting.
- Fine-tuning a local transcription model for voice (like Cactus Whistle).
- Smart routing for models so tasks can be classified by type and routed to the best model for that job, respecting user preferences.
- A local tool runner (like Cactus Needle) that periodically gets fine-tuned based on usage so it learns what the user does, when, and their preferences—rather than accumulating a pile of brittle rules.
- Historical capture of sessions or turns as vector embeddings or TypeSafe Jev-like classification with compacted synopses for future feedback.

## Why Bridle?
Most agent harnesses are products that drive the user to buy a particular service (i.e., an AI-model API). A truly adaptive application is one where the user can perform the tasks they need and access services according to the context of the work—rather than adapting their workflow to a particular infrastructure.

## Initial Architecture Direction
- A headless daemon that can drive a CLI, TUI, or build/attach to its own GUI (such as a lightweight Tauri client).
- Base stack: **daemon + `libSQL` + plugins**.
