package dev.flex.runtime

import org.json.JSONObject

/** Contains private connection credentials; encode only for App-controlled transfer. */
class ClientConfiguration private constructor(internal val encoded: String) {
    fun encode(): String = encoded

    override fun toString(): String = "ClientConfiguration(<private>)"

    companion object {
        fun decode(encoded: String): ClientConfiguration = ClientConfiguration(encoded)
    }
}

class CrossProcessOptions private constructor(internal val input: String) {
    companion object {
        fun server(
            realm: String? = null,
            backend: String? = null,
            directory: String? = null,
        ): CrossProcessOptions {
            val input = JSONObject().put("role", "server")
            if (realm != null) input.put("realm", realm)
            if (backend != null) input.put("backend", backend)
            if (directory != null) input.put("directory", directory)
            return CrossProcessOptions(input.toString())
        }

        fun client(host: ClientConfiguration): CrossProcessOptions {
            require(JSONObject(host.encoded).getString("role") == "client") {
                "Invalid client configuration"
            }
            return CrossProcessOptions(host.encoded)
        }
    }
}

/** All instances and language bindings share this process lifecycle. */
class FlexRuntime {
    private val binding = BootstrapBinding()

    /** Optional; first communication otherwise initializes local mode lazily. */
    suspend fun initialize(
        resources: JSONObject = JSONObject(),
        debugEnabled: Boolean = false,
        debugRemote: Boolean = false,
        crossProcess: CrossProcessOptions? = null,
    ) {
        binding.command(
            1,
            input =
                JSONObject()
                    .put("resources", resources)
                    .put(
                        "debug",
                        JSONObject().put("enabled", debugEnabled).put("remote", debugRemote),
                    ),
        )
        if (crossProcess != null) enableCrossProcess(crossProcess)
    }

    /** Equal effective settings share one upgrade and are idempotent after success. */
    suspend fun enableCrossProcess(options: CrossProcessOptions) {
        binding.command(15, input = JSONObject(options.input))
    }

    suspend fun exportClientConfiguration(): ClientConfiguration =
        ClientConfiguration.decode(binding.command(16).data.toString())

    /** Process-wide; unrelated to closing a single Flex adapter. */
    suspend fun shutdown() {
        binding.command(17)
    }
}
