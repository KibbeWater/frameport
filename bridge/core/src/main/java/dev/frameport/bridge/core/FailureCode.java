package dev.frameport.bridge.core;

/** The codes a {@code failed} message can carry. */
public enum FailureCode {
	INVALID_REQUEST,
	BUSY,
	REPLAY_LOAD_FAILED,
	EDITOR_STATE_INVALID,
	UNSUPPORTED_SETTING,
	UNSUPPORTED_ENCODER,
	SCENE_UNSUPPORTED,
	SCENE_FAILED,
	ENCODER_FAILED,
	OUT_OF_DISK,
	EXPORT_FAILED,
	INTERNAL
}
