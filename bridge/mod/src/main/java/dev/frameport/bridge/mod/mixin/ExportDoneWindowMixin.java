package dev.frameport.bridge.mod.mixin;

import com.mojang.blaze3d.platform.NativeImage;
import com.moulberry.flashback.editor.ui.windows.ExportDoneWindow;
import dev.frameport.bridge.core.FailureCode;
import dev.frameport.bridge.core.JobFailure;
import dev.frameport.bridge.mod.ActiveExport;
import java.io.IOException;
import java.nio.file.Files;
import org.spongepowered.asm.mixin.Mixin;
import org.spongepowered.asm.mixin.injection.At;
import org.spongepowered.asm.mixin.injection.Inject;
import org.spongepowered.asm.mixin.injection.callback.CallbackInfo;

/** Keeps the "export done" window away, since nobody is there to close it. */
@Mixin(value = ExportDoneWindow.class, remap = false)
abstract class ExportDoneWindowMixin {
	@Inject(method = "addFinishedExportEntry", at = @At("HEAD"), cancellable = true)
	private static void frameport$finished(ExportDoneWindow.FinishedExportEntry finished, CallbackInfo ci) {
		ActiveExport export = ActiveExport.running();
		if (export == null) {
			return;
		}
		ci.cancel();
		FinishedExportEntryAccessor entry = (FinishedExportEntryAccessor) (Object) finished;
		NativeImage thumbnail = entry.frameport$thumbnail();
		if (thumbnail != null) {
			// The window would have owned and closed it.
			thumbnail.close();
		}
		if (entry.frameport$errorMovingToOutput()) {
			export.moveFailed(new JobFailure(FailureCode.EXPORT_FAILED, "The video could not be moved into place."));
			try {
				Files.deleteIfExists(entry.frameport$outputLocation());
			} catch (IOException e) {
				export.moveFailed(new JobFailure(FailureCode.EXPORT_FAILED,
						"The video could not be moved into place, and its temporary file is still there.", e));
			}
		}
	}
}
