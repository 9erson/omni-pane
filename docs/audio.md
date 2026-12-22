# Audio in Omni Pane

## Listen and inspect

Use Space to play or pause, click the channel display to seek, and use Set A and Set B to loop a range. The loop follows the playback timer and can overshoot by a tick. Add marker stores a timestamp for this tab. Next marker also visits WAV cues, FLAC tracks and chapters reported by the container. Loop chapter makes the current interval available for export. Changing the display to a spectrogram keeps the transport and loop intact.

The Inspector separates format, stream codec, bit depth, channel layout and tags when available. Copy Audio Technical Details copies the displayed fields. Analysis covers up to 30 minutes. The view leaves the remaining timeline blank and labels the unavailable tail. Peak, RMS level and the count of samples reaching full scale refer to the analyzed portion. The count flags potential clipping. The waveform shows up to eight channels. The spectrogram samples short windows of the first channel and serves as an overview.

## Edit and save

Edit requires a writable PCM16 RIFF/WAVE file up to 128 MiB. Drag over the waveform to select, or click to set the paste point. Fades, normalization, cuts, trims and pastes use the same undo history. Play auditions the saved file while retaining pending waveform edits.

Save preserves RIFF chunks, their order and padding. When a cue, loop or unrecognized chunk might depend on sample positions, editing keeps the timeline length fixed. Export a selection to start a new timeline. Save checks the loaded revision, including a fingerprint of the entire file, even after a disk change has been reported. If the file changed, select all and export a WAV copy to keep both versions.

## Export a copy

Edit a WAV Copy creates a sibling PCM16 file and opens it for editing. The Inspector and command palette also offer WAV, FLAC, AAC in M4A, MP3 and tag JSON. The palette includes Opus, cover PNG, AAC stream extraction, raw AAC remux to M4A and Cancel Audio Export. Files use a `-copy` suffix and a number when needed. Publishing requires a writable source directory and a filesystem supporting hard links.

Audio conversions in Edit use the selected samples from the current buffer. In Play they use the full unsaved buffer if one exists, otherwise the selected stream on disk or its A/B interval. Solo affects monitoring. AAC extraction and remux use the entire compatible disk stream. Artwork and tag reports come from the source. Edit tags for copy writes title, artist and album to a new FLAC file. These fields are temporary export options.

Converted audio omits original tags, artwork, cue points and extra chunks. PCM16 conversion reduces higher bit depths. Lossless encoding of a decoded lossy recording cannot recover missing detail. AAC, MP3 and Opus listening copies use lossy encoding.

## Optional tools and limits

Built-in decoders handle common WAV, MP3, FLAC, Vorbis and AAC streams. Local FFmpeg and ffprobe add metadata, stream selection, solo, indexed raw AAC playback, Opus, ALAC, AIFF and CAF support, and additional export formats. Omni Pane checks `/opt/homebrew/bin`, `/usr/local/bin` and `/usr/bin`. Available codecs depend on the installed binaries. Without them, supported built-in decoders can still produce PCM16 editing copies.

Fallback playback decodes to a temporary WAV before starting. Jobs time out after two minutes. The size limits are 128 MiB for editing copies, 512 MiB for other FFmpeg outputs and 2 MiB for probe reports. Cancelled conversions discard staging files. Temporary playback files are released when replaced or the tab closes.
