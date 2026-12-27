package dev.frameport.scene.api;

/** One staged shot. Every method runs on the client thread. */
public interface Scene {
	/**
	 * Whether everything has loaded. Polled after {@link SceneProvider#open} until it is true. The game runs its waiting
	 * tasks in between, but no time passes in the replay. Takes at most two minutes.
	 */
	default boolean ready() throws Exception {
		return true;
	}

	/**
	 * Called before each frame, also before those that are thrown away. Many frames can have the same time: while
	 * shaders warm up, it stays at the first frame of the shot.
	 */
	default void frame(SceneTime time) throws Exception {
	}

	/**
	 * Adds, changes or removes what the frame shows of entities. Called once for the picture and once more for the
	 * shadows if a shader pack draws them, sometimes repeatedly for the same frame. The result may depend only on the
	 * time, never on how often this was called.
	 */
	default void entities(EntityPass pass) throws Exception {
	}

	/**
	 * Called once at the end, also after a failure or a cancellation. Blocks and textures from the context are put back
	 * without help. Undo everything else here, because the same game renders the next shot.
	 */
	default void close() throws Exception {
	}
}
