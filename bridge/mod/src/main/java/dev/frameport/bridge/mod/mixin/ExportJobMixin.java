package dev.frameport.bridge.mod.mixin;

import com.llamalad7.mixinextras.injector.ModifyExpressionValue;
import com.llamalad7.mixinextras.injector.ModifyReturnValue;
import com.llamalad7.mixinextras.injector.wrapmethod.WrapMethod;
import com.llamalad7.mixinextras.injector.wrapoperation.Operation;
import com.llamalad7.mixinextras.injector.wrapoperation.WrapOperation;
import com.mojang.blaze3d.pipeline.RenderTarget;
import com.moulberry.flashback.exporting.ExportJob;
import com.moulberry.flashback.playback.ReplayServer;
import dev.frameport.bridge.core.FailureCode;
import dev.frameport.bridge.core.JobFailure;
import dev.frameport.bridge.mod.ActiveExport;
import dev.frameport.bridge.mod.HiddenWindow;
import java.io.IOException;
import java.util.List;
import net.minecraft.client.DeltaTracker;
import org.spongepowered.asm.mixin.Mixin;
import org.spongepowered.asm.mixin.Shadow;
import org.spongepowered.asm.mixin.injection.At;
import org.spongepowered.asm.mixin.injection.Inject;
import org.spongepowered.asm.mixin.injection.callback.CallbackInfo;
import org.spongepowered.asm.mixin.injection.callback.CallbackInfoReturnable;

/** Watches the bridge's own export from inside, because it blocks the client thread until it is done. */
@Mixin(value = ExportJob.class, remap = false)
abstract class ExportJobMixin {
	@Shadow
	private int writtenFrames;
	@Shadow
	private double currentTickDouble;

	/** An error would otherwise leave the frame loop and crash the game. */
	@WrapMethod(method = "run")
	private void frameport$run(Operation<Void> original) {
		ActiveExport export = ActiveExport.of(this);
		if (export == null) {
			original.call();
			return;
		}
		export.begin();
		Throwable error = null;
		try {
			original.call();
		} catch (Throwable e) {
			error = e;
		}
		export.end(writtenFrames, error);
	}

	@Inject(method = "setServerTickAndWait", at = @At("HEAD"))
	private void frameport$seek(ReplayServer server, int tick, boolean force, CallbackInfo ci) {
		ActiveExport export = ActiveExport.of(this);
		if (export != null) {
			export.seeking();
		}
	}

	/** Flashback waits here without a limit, also for a server that is gone. */
	@Inject(
			method = "setServerTickAndWait",
			at = @At(value = "INVOKE", target = "Ljava/util/concurrent/locks/LockSupport;parkNanos(Ljava/lang/Object;J)V"))
	private void frameport$waitForServer(ReplayServer server, int tick, boolean force, CallbackInfo ci)
			throws JobFailure {
		if (ActiveExport.of(this) != null && !server.isRunning()) {
			throw new JobFailure(FailureCode.EXPORT_FAILED, "The replay stopped during the export.");
		}
	}

	/** Flashback renders at least 60 frames at the export size before it keeps the first one. */
	@ModifyExpressionValue(method = "doExport", at = @At(value = "CONSTANT", args = "intValue=60", ordinal = 0))
	private int frameport$warmupFrames(int minimum) {
		ActiveExport export = ActiveExport.of(this);
		return export == null ? minimum : Math.max(minimum, export.warmupFrames());
	}

	@Inject(
			method = "doExport",
			at = @At(
					value = "INVOKE",
					target = "Lcom/moulberry/flashback/exporting/ExportJob;setup(Lcom/moulberry/flashback/playback/ReplayServer;)V",
					shift = At.Shift.AFTER))
	private void frameport$positioned(CallbackInfo ci) throws JobFailure, IOException {
		ActiveExport export = ActiveExport.of(this);
		if (export != null) {
			export.positioned();
		}
	}

	@ModifyReturnValue(method = "calculateTicks", at = @At("RETURN"))
	private static List<?> frameport$trim(List<?> ticks) {
		ActiveExport export = ActiveExport.running();
		return export == null ? ticks : export.trim(ticks);
	}

	@Inject(
			method = "doExport",
			at = @At(
					value = "INVOKE",
					target = "Lcom/moulberry/flashback/exporting/SaveableFramebufferQueue;take()Lcom/moulberry/flashback/exporting/SaveableFramebuffer;"))
	private void frameport$frameTaken(CallbackInfo ci) {
		ActiveExport export = ActiveExport.of(this);
		if (export != null) {
			export.frameTaken();
		}
	}

	@Shadow
	private static void finishHiddenFrame() {
		throw new AssertionError();
	}

	@WrapOperation(
			method = "doExport",
			at = @At(
					value = "INVOKE",
					target = "Lcom/moulberry/flashback/exporting/ExportJob;render(Lcom/mojang/blaze3d/pipeline/RenderTarget;Lnet/minecraft/client/DeltaTracker$Timer;)V"))
	private void frameport$renderComplete(RenderTarget target, DeltaTracker.Timer timer, Operation<Void> original)
			throws JobFailure, IOException {
		ActiveExport export = ActiveExport.of(this);
		if (export == null) {
			original.call(target, timer);
			return;
		}
		export.beforeRender(currentTickDouble);
		original.call(target, timer);
		export.terrain().complete(() -> {
			finishHiddenFrame();
			original.call(target, timer);
		});
		export.afterRender(currentTickDouble);
	}

	@Inject(method = "finishFrameNormal", at = @At("HEAD"))
	private void frameport$frameRendered(RenderTarget target, int index, int total, CallbackInfoReturnable<Boolean> cir) {
		ActiveExport export = ActiveExport.of(this);
		if (export != null) {
			export.frameRendered(index + 1, total);
		}
	}

	/** True means that the person held Escape. A cancel from Frameport takes the same path. */
	@ModifyReturnValue(method = "finishFrameNormal", at = @At("RETURN"))
	private boolean frameport$stop(boolean stop) {
		ActiveExport export = ActiveExport.of(this);
		return stop || export != null && export.observer().stopRequested();
	}

	@Inject(method = "finishFrameFinal", at = @At("HEAD"))
	private void frameport$finishing(RenderTarget target, String text, boolean force, CallbackInfo ci) {
		ActiveExport export = ActiveExport.of(this);
		if (export != null) {
			export.observer().onFinishing();
		}
	}

	/** Flashback shows its progress in the window and waits for the display each time. Nobody sees a hidden one. */
	@ModifyExpressionValue(
			method = "finishFrame",
			at = @At(value = "INVOKE", target = "Lcom/mojang/blaze3d/platform/Window;isIconified()Z"))
	private boolean frameport$skipPreview(boolean iconified) {
		return iconified || HiddenWindow.ON;
	}

	@Inject(method = "finishFrame", at = @At("HEAD"))
	private void frameport$framePresented(RenderTarget target, List<String> lines, boolean force, boolean cancellable,
			CallbackInfoReturnable<Boolean> cir) {
		ActiveExport export = ActiveExport.of(this);
		if (export != null) {
			export.framePresented();
		}
	}
}
