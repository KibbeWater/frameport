package dev.frameport.bridge.core;

import java.io.IOException;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.ArrayList;
import java.util.List;

/** A game that exports instantly. Tests switch single steps to fail or to wait. */
final class FakeBackend implements ExportBackend {
	static final ClientInfo INFO = new ClientInfo("26.3", "0.19.5", "0.50.0", "0.1.0", "1.11.7", null,
			List.of(new Encoder("libx264", Codec.H264), new Encoder("h264_nvenc", Codec.H264)), 16384,
			List.of(new SceneProviderInfo("com.example.staging", 1, List.of(1, 2), "staging", "1.2.0")));

	/** What {@link #runExport} does after the frames before {@link #stopAt}. */
	interface Ending {
		void end(ExportObserver observer, int rendered) throws IOException;
	}

	final List<String> calls = new ArrayList<>();
	boolean ready = true;
	boolean replayReady = true;
	boolean settled = true;
	boolean startsExport = true;
	boolean stagesScene = true;
	boolean worldChanged;
	JobRequest last;
	JobFailure validateError;
	JobFailure prepareError;
	Runnable duringOpen = () -> {
	};
	Runnable onHalfway = () -> {
	};
	/** Runs between two looks at whether the export is still held. */
	Runnable whileHeld = () -> {
	};
	Ending ending = (observer, rendered) -> observer.onEnded(rendered);
	ExportObserver.EncoderStart encoder = new ExportObserver.EncoderStart("libx264", 1080, 1920, 32_000_000);
	int frames = 8;
	boolean quit;

	private boolean open;
	private JobRequest pending;
	private ExportObserver observer;

	/** What Flashback does between two frames when a job is waiting. */
	void runExport() throws IOException {
		if (pending == null || !startsExport) {
			return;
		}
		JobRequest request = pending;
		pending = null;
		observer.onSeeking();
		if (request.scene() != null) {
			if (stagesScene) {
				observer.onSceneReady();
			}
			observer.onSceneClosed(new SceneReport(INFO.sceneProviders().getFirst(), request.scene().providerApi(),
					request.scene().assets().size(), 12, 3, 1, List.of("One row was empty.")), worldChanged);
		}
		while (observer.held() && !observer.stopRequested()) {
			whileHeld.run();
			observer.onSeeking();
		}
		if (observer.stopRequested()) {
			observer.onError(new IOException("stopped"));
			return;
		}
		observer.onApplied(new Applied(60, request.supersampling(), request.shaders() ? "Example Shaders" : null));
		observer.onWarmupFrame();
		int rendered = 0;
		while (rendered < frames && !observer.stopRequested()) {
			if (rendered == 0) {
				observer.onEncoderStarted(encoder);
			}
			rendered++;
			observer.onFrame(rendered, frames);
			if (rendered == frames / 2) {
				onHalfway.run();
			}
		}
		observer.onFinishing();
		Files.writeString(request.output(), "video");
		ending.end(observer, rendered);
	}

	@Override
	public boolean clientReady() {
		return ready;
	}

	@Override
	public ClientInfo describe() {
		return INFO;
	}

	@Override
	public void validate(JobRequest request) throws JobFailure {
		calls.add("validate");
		if (validateError != null) {
			throw validateError;
		}
	}

	@Override
	public boolean replayOpen() {
		return open;
	}

	@Override
	public void openReplay(Path replay) {
		calls.add("open");
		duringOpen.run();
		open = true;
	}

	@Override
	public boolean replayReady() {
		return replayReady;
	}

	@Override
	public void prepare(JobRequest request) throws JobFailure {
		calls.add("prepare");
		if (prepareError != null) {
			throw prepareError;
		}
	}

	@Override
	public boolean settled() {
		return settled;
	}

	@Override
	public void startExport(JobRequest request, ExportObserver observer) {
		calls.add("export");
		last = request;
		pending = request;
		this.observer = observer;
	}

	@Override
	public void withdrawExport() {
		pending = null;
	}

	@Override
	public void quit() {
		quit = true;
	}
}
