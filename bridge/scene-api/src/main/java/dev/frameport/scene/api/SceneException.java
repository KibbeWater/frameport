package dev.frameport.scene.api;

/**
 * Fails the shot with a message for its author. The message is shown on another computer, so it must not contain a
 * path. Other exceptions only show their type.
 */
public final class SceneException extends Exception {
	private static final long serialVersionUID = 1L;

	public SceneException(String message) {
		super(message);
	}

	public SceneException(String message, Throwable cause) {
		super(message, cause);
	}
}
