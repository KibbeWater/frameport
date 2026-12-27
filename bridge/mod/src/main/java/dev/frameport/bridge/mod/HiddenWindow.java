package dev.frameport.bridge.mod;

/** Frameport asks for a game without a visible window. Flashback draws the video next to the window, not in it. */
public final class HiddenWindow {
	public static final boolean ON = "hidden".equals(System.getProperty("frameport.window"));

	private HiddenWindow() {
	}
}
