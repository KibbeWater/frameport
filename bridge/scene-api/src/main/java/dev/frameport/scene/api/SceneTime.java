package dev.frameport.scene.api;

/**
 * When a frame happens. It follows from the shot alone, so it does not depend on the speed of the computer, the frame
 * rate of the video or the number of warm-up frames.
 *
 * @param startTick the shot's first replay tick
 * @param shotTick ticks since {@code startTick}, with a fraction. There are 20 per second of replay. Keyframes for
 *     speed and freeze change how fast it runs
 * @param frame index of the video frame. While {@code warmup}, the one that comes next
 * @param warmup whether the frame is thrown away
 */
public record SceneTime(int startTick, double shotTick, int frame, boolean warmup) {
	/** The same moment on the clock of the replay. */
	public double replayTick() {
		return startTick + shotTick;
	}
}
