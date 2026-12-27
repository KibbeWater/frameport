package dev.frameport.bridge.mod.mixin;

import com.mojang.blaze3d.platform.NativeImage;
import com.moulberry.flashback.editor.ui.windows.ExportDoneWindow;
import java.nio.file.Path;
import org.spongepowered.asm.mixin.Mixin;
import org.spongepowered.asm.mixin.gen.Accessor;

@Mixin(value = ExportDoneWindow.FinishedExportEntry.class, remap = false)
public interface FinishedExportEntryAccessor {
	@Accessor("outputLocation")
	Path frameport$outputLocation();

	@Accessor("errorMovingToOutput")
	boolean frameport$errorMovingToOutput();

	@Accessor("thumbnail")
	NativeImage frameport$thumbnail();
}
