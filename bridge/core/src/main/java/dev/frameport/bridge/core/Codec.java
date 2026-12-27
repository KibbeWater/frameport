package dev.frameport.bridge.core;

import java.util.Locale;

/** Video codecs the protocol knows. */
public enum Codec {
	H264,
	H265,
	AV1,
	PRORES;

	public String wireName() {
		return name().toLowerCase(Locale.ROOT);
	}

	static Codec parse(String name) throws JobFailure {
		for (Codec codec : values()) {
			if (codec.wireName().equals(name)) {
				return codec;
			}
		}
		throw new JobFailure(FailureCode.UNSUPPORTED_SETTING, "The codec is not supported.");
	}
}
