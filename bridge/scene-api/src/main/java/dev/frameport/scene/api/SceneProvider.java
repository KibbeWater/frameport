package dev.frameport.scene.api;

/**
 * Stages shots for Frameport. A Fabric mod offers one with the entrypoint {@value #ENTRYPOINT}, and names it in its
 * {@code fabric.mod.json}:
 *
 * <pre>{@code
 * "entrypoints": { "frameport-scene": ["com.example.MyProvider"] },
 * "custom": { "frameport:scene": { "interface": 1, "provider": "com.example.staging", "api": [1] } }
 * }</pre>
 *
 * <p>Frameport opens the replay, seeks, moves the camera, exports and closes the game. A provider must do none of
 * that. It only adds to the picture.
 */
public interface SceneProvider {
	/** Version of these interfaces. Raised when a provider would have to change. */
	int INTERFACE_VERSION = 1;
	String ENTRYPOINT = "frameport-scene";

	/**
	 * Reads what the shot brings and stages it. Called once per shot on the client thread. The replay is at the shot's
	 * first tick, its camera is in place, and no frame of the export has been rendered.
	 *
	 * <p>Anything thrown here or by the scene fails the shot.
	 */
	Scene open(SceneContext context) throws Exception;
}
