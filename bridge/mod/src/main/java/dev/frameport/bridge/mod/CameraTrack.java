package dev.frameport.bridge.mod;

import com.google.gson.stream.JsonWriter;
import dev.frameport.bridge.core.JobRequest;
import java.io.IOException;
import java.nio.file.Files;
import net.minecraft.client.Camera;
import net.minecraft.client.Minecraft;
import org.joml.Matrix4f;
import org.joml.Quaternionf;

/** Writes where the camera was in every frame, for work on the video outside the game. */
final class CameraTrack implements AutoCloseable {
	static final String FILE = "camera.json";

	private final int startTick;
	private final JsonWriter json;
	private float far;

	CameraTrack(JobRequest request) throws IOException {
		startTick = request.startTick();
		json = new JsonWriter(Files.newBufferedWriter(request.files().resolve(FILE)));
		json.beginObject();
		json.name("version").value(1);
		json.name("width").value(request.width());
		json.name("height").value(request.height());
		json.name("fps").value(request.fps());
		json.name("start_tick").value(startTick);
		json.name("frames").beginArray();
	}

	/** Call it right after the frame was drawn. */
	void add(double shotTick) throws IOException {
		var camera = Minecraft.getInstance().gameRenderer.gameRenderState().levelRenderState.cameraRenderState;
		Matrix4f view = camera.viewRotationMatrix;
		Quaternionf rotation = view.getNormalizedRotation(new Quaternionf()).conjugate();
		far = camera.depthFar;
		json.beginObject();
		json.name("tick").value(startTick + shotTick);
		json.name("position").beginArray().value(camera.pos.x()).value(camera.pos.y()).value(camera.pos.z()).endArray();
		json.name("rotation").beginArray().value(rotation.x()).value(rotation.y()).value(rotation.z())
				.value(rotation.w()).endArray();
		json.name("yaw").value(camera.yRot);
		json.name("pitch").value(camera.xRot);
		// The vertical scale of the projection is the same in every depth convention.
		json.name("fov").value(Math.toDegrees(2 * Math.atan(1 / Math.abs(camera.projectionMatrix.m11()))));
		json.endObject();
	}

	@Override
	public void close() throws IOException {
		json.endArray();
		json.name("near").value(Camera.PROJECTION_Z_NEAR);
		json.name("far").value(far);
		json.endObject();
		json.close();
	}
}
