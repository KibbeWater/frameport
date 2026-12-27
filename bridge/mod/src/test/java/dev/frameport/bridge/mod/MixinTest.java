package dev.frameport.bridge.mod;

import static org.junit.jupiter.api.Assertions.assertTrue;

import com.mojang.blaze3d.platform.Window;
import com.moulberry.flashback.editor.ui.windows.ExportDoneWindow;
import com.moulberry.flashback.exporting.ExportJob;
import com.moulberry.flashback.exporting.FlashbackFFmpegFrameRecorder;
import com.moulberry.flashback.exporting.SaveableFramebuffer;
import com.moulberry.flashback.exporting.TransformDepthUniform;
import com.moulberry.flashback.state.EditorStateManager;
import java.util.Arrays;
import net.minecraft.client.Minecraft;
import net.minecraft.client.gui.components.toasts.ToastManager;
import net.minecraft.client.renderer.LevelRenderer;
import net.minecraft.client.renderer.SectionOcclusionGraph;
import net.minecraft.client.renderer.extract.LevelExtractor;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.params.ParameterizedTest;
import org.junit.jupiter.params.provider.ValueSource;

/**
 * Loads each class that the bridge changes through Fabric's class loader, without starting the game. Loading fails
 * when an injection does not match this version of Flashback or Minecraft.
 */
class MixinTest {
	@ParameterizedTest
	@ValueSource(classes = {
			Minecraft.class,
			ExportJob.class,
			ExportDoneWindow.class,
			ExportDoneWindow.FinishedExportEntry.class,
			FlashbackFFmpegFrameRecorder.class,
			EditorStateManager.class,
			LevelExtractor.class,
			LevelRenderer.class,
			SectionOcclusionGraph.class,
			ToastManager.class,
			TransformDepthUniform.class,
			SaveableFramebuffer.class,
			Window.class,
	})
	void injectionsApply(Class<?> target) {
		assertChanged(target);
	}

	/** Private to Iris, so it can only be named. */
	@Test
	void shadowsOfIrisAreHooked() throws ClassNotFoundException {
		assertChanged(Class.forName("net.irisshaders.iris.shadows.ShadowRenderer", false,
				MixinTest.class.getClassLoader()));
	}

	private static void assertChanged(Class<?> target) {
		assertTrue(Arrays.stream(target.getDeclaredMethods()).anyMatch(m -> m.getName().contains("frameport$")),
				() -> target + " was loaded without the bridge's changes");
	}
}
