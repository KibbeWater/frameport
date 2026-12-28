package dev.frameport.bridge.core;

/** Hears about a running export. Called on the client thread, from inside the export. */
public interface ExportObserver {
	/** The export is moving the replay to its first tick. */
	void onSeeking();

	/** A frame that is thrown away is about to render. */
	void onWarmupFrame();

	void onEncoderStarted(EncoderStart encoder);

	/** The job's scene is staged. No frame has rendered yet. */
	void onSceneReady();

	/** Called before the closing call if a scene was started, also when it failed. */
	void onSceneClosed(SceneReport report, boolean worldChanged);

	/** Called before the closing call of an export that rendered. */
	void onApplied(Applied applied);

	/** {@code done} real frames out of {@code total} have rendered. */
	void onFrame(int done, int total);

	/** Every frame has rendered and the encoder is catching up. */
	void onFinishing();

	/**
	 * Whether the export has to wait before its first frame, because another game is using the graphics card. Asking
	 * tells Frameport that everything before that frame is done.
	 */
	boolean held();

	/** Whether the export should end as soon as it safely can. */
	boolean stopRequested();

	/** Closing call: the export returned and its file is closed. {@code framesWritten} went to the encoder. */
	void onEnded(int framesWritten);

	/** Closing call: the export stopped with an error. */
	void onError(Throwable error);

	/** What the encoder was opened with, read back from the encoder itself. */
	record EncoderStart(String name, int width, int height, long bitrate) {
	}
}
