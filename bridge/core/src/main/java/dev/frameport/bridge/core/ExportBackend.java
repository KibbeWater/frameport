package dev.frameport.bridge.core;

import java.nio.file.Path;

/**
 * The game as the protocol core sees it. The real one drives Flashback, tests use a fake.
 *
 * <p>Every method runs on the client thread.
 */
public interface ExportBackend {
	/** Whether the game has finished starting and could open a replay now. */
	boolean clientReady();

	ClientInfo describe();

	/** Fails for anything this client cannot export exactly as asked. */
	void validate(JobRequest request) throws JobFailure;

	boolean replayOpen();

	/** Starts opening a replay and closes any other. May render frames before it returns. */
	void openReplay(Path replay) throws JobFailure;

	/** Polled once per frame after {@link #openReplay}. Fails if the replay will never be ready. */
	boolean replayReady() throws JobFailure;

	/** Loads the editor state and moves the open replay close to the first frame. */
	void prepare(JobRequest request) throws JobFailure;

	/** Polled once per frame after {@link #prepare}: true once the world around the camera is loaded. */
	boolean settled() throws JobFailure;

	/** Arranges for the export to run. It ends with exactly one closing call on {@code observer}. */
	void startExport(JobRequest request, ExportObserver observer) throws JobFailure;

	/** Takes back a {@link #startExport} that has not started to run. Does nothing otherwise. */
	void withdrawExport();

	/** Closes the game the normal way. */
	void quit();
}
