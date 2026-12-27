package dev.frameport.bridge.mod.mixin;

import dev.frameport.bridge.mod.BridgeClient;
import net.minecraft.client.Minecraft;
import org.spongepowered.asm.mixin.Mixin;
import org.spongepowered.asm.mixin.injection.At;
import org.spongepowered.asm.mixin.injection.Inject;
import org.spongepowered.asm.mixin.injection.callback.CallbackInfo;

@Mixin(Minecraft.class)
abstract class MinecraftMixin {
	@Inject(method = "runTick(Z)V", at = @At("HEAD"))
	private void frameport$frame(boolean advanceGameTime, CallbackInfo ci) {
		BridgeClient.frame();
	}
}
