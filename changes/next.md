### New features
- [agent] `agent hostctl notify --config hostctl.toml --title T --text X` sends a notification through the host service; the owner's notify command gets the file with the title and the text. At most 30 an hour; a title of more than 120 characters or a text of more than 8192 bytes is refused.
