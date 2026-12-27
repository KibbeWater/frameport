package dev.frameport.bridge.core;

import java.util.regex.Pattern;

/** Ends an attempt. The message goes to the host, so it must not contain a path. */
public final class JobFailure extends Exception {
	private static final long serialVersionUID = 1L;

	private static final Pattern DISK_FULL_ERROR = Pattern.compile("error -28\\b");

	private final FailureCode code;

	public JobFailure(FailureCode code, String message) {
		super(message);
		this.code = code;
	}

	public JobFailure(FailureCode code, String message, Throwable cause) {
		super(message, cause);
		this.code = code;
	}

	public FailureCode code() {
		return code;
	}

	/** Turns whatever stopped an export into a code and a sentence without paths. */
	public static JobFailure fromExport(Throwable error) {
		if (error instanceof JobFailure failure) {
			return failure;
		}
		boolean encoder = false;
		int depth = 0;
		for (Throwable t = error; t != null && depth < 16; t = t.getCause(), depth++) {
			if (t instanceof JobFailure failure) {
				return failure;
			}
			if (isDiskFull(t.getMessage())) {
				return new JobFailure(FailureCode.OUT_OF_DISK, "The disk is full.", error);
			}
			encoder |= t.getClass().getName().contains("FFmpeg");
		}
		return encoder
				? new JobFailure(FailureCode.ENCODER_FAILED, "The video encoder stopped with an error.", error)
				: new JobFailure(FailureCode.EXPORT_FAILED, "Flashback stopped the export with an error.", error);
	}

	private static boolean isDiskFull(String message) {
		if (message == null) {
			return false;
		}
		// FFmpeg reports ENOSPC as error -28. The others are what macOS, Linux and Windows say.
		return DISK_FULL_ERROR.matcher(message).find()
				|| message.contains("No space left on device")
				|| message.contains("not enough space on the disk");
	}
}
