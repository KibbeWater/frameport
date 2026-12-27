package dev.frameport.bridge.mod.mixin;

import com.moulberry.flashback.state.EditorState;
import com.moulberry.flashback.state.EditorStateManager;
import java.util.UUID;
import java.util.concurrent.locks.ReentrantLock;
import org.spongepowered.asm.mixin.Mixin;
import org.spongepowered.asm.mixin.gen.Accessor;

@Mixin(value = EditorStateManager.class, remap = false)
public interface EditorStateManagerAccessor {
	@Accessor("lock")
	static ReentrantLock frameport$lock() {
		throw new AssertionError();
	}

	@Accessor("current")
	static void frameport$setCurrent(EditorState state) {
		throw new AssertionError();
	}

	@Accessor("currentUuid")
	static void frameport$setCurrentUuid(UUID uuid) {
		throw new AssertionError();
	}
}
