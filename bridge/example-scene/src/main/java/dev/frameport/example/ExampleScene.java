package dev.frameport.example;

import dev.frameport.scene.api.EntityPass;
import dev.frameport.scene.api.Scene;
import dev.frameport.scene.api.SceneContext;
import java.util.List;
import net.minecraft.client.renderer.entity.state.AvatarRenderState;
import net.minecraft.core.BlockPos;
import net.minecraft.core.ClientAsset;
import net.minecraft.util.LightCoordsUtil;
import net.minecraft.world.entity.EntityTypes;
import net.minecraft.world.entity.player.PlayerModelType;
import net.minecraft.world.entity.player.PlayerSkin;
import net.minecraft.world.level.LightLayer;

/** Draws the figures. Picture and shadows ask for the same time, so they get the same pose. */
final class ExampleScene implements Scene {
	private static final float HEIGHT = 1.8f;

	private final SceneContext context;
	private final List<Figure> figures;
	private final double speed;
	private final boolean keepPlayers;

	ExampleScene(SceneContext context, List<Figure> figures, double speed, boolean keepPlayers) {
		this.context = context;
		this.figures = figures;
		this.speed = speed;
		this.keepPlayers = keepPlayers;
	}

	@Override
	public void entities(EntityPass pass) {
		var shown = pass.state().entityRenderStates;
		if (!keepPlayers) {
			shown.removeIf(state -> state.entityType == EntityTypes.PLAYER);
		}
		double tick = pass.time().shotTick() * speed;
		for (int i = 0; i < figures.size(); i++) {
			shown.add(draw(figures.get(i), i, tick, pass));
		}
	}

	private AvatarRenderState draw(Figure figure, int index, double tick, EntityPass pass) {
		Path.Pose pose = figure.path().at(tick);
		var camera = pass.camera().position();
		AvatarRenderState state = new AvatarRenderState();
		state.entityType = EntityTypes.PLAYER;
		// Recorded entities count upwards from zero.
		state.id = Integer.MIN_VALUE + index;
		state.x = pose.x();
		state.y = pose.y();
		state.z = pose.z();
		state.distanceToCameraSq = camera.distanceToSqr(pose.x(), pose.y(), pose.z());
		state.ageInTicks = (float) tick;
		state.boundingBoxWidth = 0.6f;
		state.boundingBoxHeight = HEIGHT;
		state.eyeHeight = 1.62f;
		state.lightCoords = light(BlockPos.containing(pose.x(), pose.y() + 1, pose.z()));
		state.bodyRot = (float) pose.yaw();
		state.scale = 1;
		state.ageScale = 1;
		state.walkAnimationPos = (float) (pose.walked() * 4);
		state.walkAnimationSpeed = (float) Math.min(1, pose.speed() * 4);
		state.speedValue = 1;
		state.skin = PlayerSkin.insecure(new ClientAsset.ResourceTexture(figure.skin(), figure.skin()), null, null,
				figure.slim() ? PlayerModelType.SLIM : PlayerModelType.WIDE);
		return state;
	}

	private int light(BlockPos position) {
		var level = context.level();
		return LightCoordsUtil.pack(level.getBrightness(LightLayer.BLOCK, position),
				level.getBrightness(LightLayer.SKY, position));
	}
}
