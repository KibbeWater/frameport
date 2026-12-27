#version 330 compatibility

// The upper half shows the picture, the lower half what the shadow pass drew.
uniform sampler2D colortex0;
uniform sampler2D shadowcolor0;

const int shadowMapResolution = 1024;
const float shadowDistance = 14.0;
// Otherwise the shadow pass looks straight down at noon.
const float sunPathRotation = -50.0;

in vec2 uv;

layout(location = 0) out vec4 color;

void main() {
	color = uv.y >= 0.5
			? texture(colortex0, vec2(uv.x, uv.y * 2.0 - 1.0))
			: texture(shadowcolor0, vec2(uv.x, uv.y * 2.0));
	color.a = 1.0;
}
