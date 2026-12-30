# Tamlil QA · macOS arm64 · run 52771026852 · f3bcb0e

Runner: arm64 Apple M1 (Virtual), 3 cores

## Run log excerpts

```text
[1m[33mwarning[0m: tamlil@0.5.12: ✅ macOS: Metal GPU acceleration ENABLED by default
thread 'qa_dump_fbank' (38413) panicked at frontend/src-tauri/tests/qa_e2e.rs:61:58:
FAILED
thread 'qa_dump_speaker_embeddings' (38419) panicked at frontend/src-tauri/tests/qa_e2e.rs:61:58:
FAILED
thread 'qa_import_speaker_labels' (38425) panicked at frontend/src-tauri/tests/qa_e2e.rs:61:58:
FAILED
thread 'qa_language_detection' (38430) panicked at frontend/src-tauri/tests/qa_e2e.rs:61:58:
FAILED
thread 'qa_meeting_vad_pipeline' (38438) panicked at frontend/src-tauri/tests/qa_e2e.rs:61:58:
FAILED
thread 'qa_speaker_identification' (38445) panicked at frontend/src-tauri/tests/qa_e2e.rs:61:58:
FAILED
thread 'qa_split_by_voice' (38450) panicked at frontend/src-tauri/tests/qa_e2e.rs:61:58:
FAILED
thread 'qa_transcription_per_clip' (38456) panicked at frontend/src-tauri/tests/qa_e2e.rs:61:58:
FAILED
thread 'qa_zipformer_per_clip' (38461) panicked at frontend/src-tauri/tests/qa_e2e.rs:61:58:
FAILED
test result: FAILED. 3 passed; 9 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.21s
[1m[91merror[0m: test failed, to rerun pass `--test qa_e2e`
```
Result: failure
