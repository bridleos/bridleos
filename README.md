# Bridle
An intelligent applicatoin that adapts to the user and to each project.

I'm envisioning something here similar to a deep-seek coding harness, but much more than a coding harness.
The deep-seak harness is based on Cordis microkernel system where everything is a plugin.
This application would be able to adapt to the user's needs in general and per project by adding or mutating plugins as needed.
One application may be well suited to a command line interface, another to a TUI, another may want to full desktop GUI.

a few examples come to mind:
* In the repository where I have all my music as text files, it would be good to have a song to HTML, plugin, a text editor, window, and skills, maybe even special special plugins that are dedicated to music.
* In a web server API project, it would function more like a coding harness, but also has the capability to allow the user to open and edit documents, view files, and then run processes like a development server.
* In a Godot game project, it would need to run the Godot engine and interact with it, install the plugin, maybe do sound effect or image generation.

Some general adaptive elements might be...
* User rhythm and style in interacting.
* fine-tuning a transcription model for voice like cactus whistle
* Smart routing for models so that tasks can be classified by their type and routed to the appropriate model that's best at that, including the user's preference for which
* We could have a tool runner like cactus needle that periodically gets fine-tuned based on usage so it learns what the user does and when and their preferences instead of developing a bunch of rules.
* We could do historical capture, obsessions or turns as vector embeddings or Jev-like classification w/ compacted synopses for future feedback

I mean, essentially what we have with most agent harnesses is a product that drives the user to buy some service;  i.e. AI-model API
A truly adaptive application would be one where the user can perform the tasks they need and access services that they need according to the context of the work rather than adapting their workflow to a particular infra.

Could it be a Tauri or Electron or Eel app that has CLI-only or GUI-only modes?  or even a small daemon that could be CLI or could build its own GUI.
Perhaps a base architecture could be daemon + libsql + plugins...
