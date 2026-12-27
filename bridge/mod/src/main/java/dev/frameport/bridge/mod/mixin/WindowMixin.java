package dev.frameport.bridge.mod.mixin;

import com.llamalad7.mixinextras.injector.ModifyExpressionValue;
import com.llamalad7.mixinextras.injector.ModifyReturnValue;
import com.mojang.blaze3d.platform.Window;
import dev.frameport.bridge.mod.HiddenWindow;
import org.lwjgl.sdl.SDLVideo;
import org.spongepowered.asm.mixin.Mixin;
import org.spongepowered.asm.mixin.injection.At;
import org.spongepowered.asm.mixin.injection.ModifyArg;
import org.spongepowered.asm.mixin.injection.ModifyVariable;

/**
 * Keeps the window hidden from its creation on. Minimizing it would not do, because the game then slows down to ten
 * frames per second between exports.
 */
@Mixin(Window.class)
abstract class WindowMixin {
	@ModifyArg(
			method = "createWindow",
			at = @At(
					value = "INVOKE",
					target = "Lcom/mojang/renderpearl/api/device/GpuBackend;createWindow(Ljava/lang/String;IIJ)J"))
	private long frameport$hide(long flags) {
		return HiddenWindow.ON ? flags | SDLVideo.SDL_WINDOW_HIDDEN : flags;
	}

	/** The options may come from an installation that is played in full screen, which changes the display. */
	@ModifyExpressionValue(
			method = "<init>*",
			at = @At(value = "INVOKE", target = "Lcom/mojang/blaze3d/platform/DisplayData;isFullscreen()Z"))
	private boolean frameport$startWindowed(boolean fullscreen) {
		return fullscreen && !HiddenWindow.ON;
	}

	@ModifyVariable(method = "setFullscreen", at = @At("HEAD"), argsOnly = true)
	private boolean frameport$stayWindowed(boolean fullscreen) {
		return fullscreen && !HiddenWindow.ON;
	}

	/** A new window counts as focused until it hears otherwise. With focus, the game would move the mouse pointer. */
	@ModifyReturnValue(method = "isFocused", at = @At("RETURN"))
	private boolean frameport$neverFocused(boolean focused) {
		return focused && !HiddenWindow.ON;
	}
}
