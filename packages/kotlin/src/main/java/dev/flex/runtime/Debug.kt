package dev.flex.runtime

import java.util.Collections
import org.json.JSONArray
import org.json.JSONObject

private fun <T> frozen(values: List<T>): List<T> = Collections.unmodifiableList(values)

private fun <T> items(array: JSONArray?, create: (JSONObject) -> T): List<T> =
    frozen((0 until (array?.length() ?: 0)).map { create(array!!.getJSONObject(it)) })

data class FlexDebugLink internal constructor(val relation: String, val target: String)

/** Copied metadata: holding a report cannot keep native data or connections alive. */
class FlexDebugResource internal constructor(v: JSONObject) {
    val id: String = v.getString("id")
    val kind: String = v.getString("kind")
    val state: String = v.getString("state")
    val detailsJson: String = v.getJSONObject("attributes").toString()
    val links: List<FlexDebugLink> =
        items(v.getJSONArray("links")) {
            FlexDebugLink(it.getString("relation"), it.getString("target"))
        }
}

class FlexDebugSource internal constructor(v: JSONObject) {
    private val data = v.getJSONObject("data")
    val source: String = v.getString("source")
    val resources: List<FlexDebugResource> =
        items(data.optJSONArray("resources"), ::FlexDebugResource)
    val nextCursor: String? = if (data.isNull("nextCursor")) null else data.getString("nextCursor")
    val eventsJson: String = data.opt("events")?.toString() ?: "null"
    val total: Int = data.optInt("total", 0)
    val collectedMicros: Long = v.getLong("collected_us")
}

data class FlexDebugMissingSource internal constructor(val source: String, val code: Int)

class FlexDebugSnapshot internal constructor(v: JSONObject) {
    val sources: List<FlexDebugSource> = items(v.getJSONArray("sources"), ::FlexDebugSource)
    val missingSources: List<FlexDebugMissingSource> =
        items(v.getJSONArray("missingSources")) {
            FlexDebugMissingSource(it.getString("source"), it.getInt("code"))
        }
    val complete: Boolean = v.getBoolean("complete")
}

class FlexDebugRetention internal constructor(v: JSONObject) {
    val resources: List<FlexDebugResource> = items(v.getJSONArray("resources"), ::FlexDebugResource)
    val partial: Boolean = v.getBoolean("partial")
}

/** Host must enable debug.enabled; peers additionally require debug.remote on both sides. */
class FlexDebug {
    private suspend fun request(query: JSONObject): JSONObject =
        try {
            BootstrapBinding().command(13, input = query).data as JSONObject
        } catch (error: BootstrapFailure) {
            throw FlexFailure(error.code)
        }

    suspend fun snapshot(
        includePeers: Boolean = false,
        source: String = "",
        cursor: String = "",
        limit: Int? = null,
        timeoutMillis: Long? = null,
        eventAfter: Long = 0,
    ): FlexDebugSnapshot =
        FlexDebugSnapshot(
            request(
                JSONObject()
                    .put("action", "snapshot")
                    .put("include_peers", includePeers)
                    .put("source", source)
                    .put("cursor", cursor)
                    .put("limit", limit)
                    .put("timeout_ms", timeoutMillis)
                    .put("event_after", eventAfter)
            )
        )

    private suspend fun one(action: String, id: String, source: String): JSONObject {
        val v = request(JSONObject().put("action", action).put("id", id).put("source", source))
        val missing = v.getJSONArray("missingSources")
        if (missing.length() > 0) throw FlexFailure(missing.getJSONObject(0).getInt("code"))
        return v.getJSONArray("sources").getJSONObject(0).getJSONObject("data")
    }

    suspend fun inspect(resourceId: String, source: String = ""): FlexDebugResource? =
        one("inspect", resourceId, source).optJSONObject("resource")?.let(::FlexDebugResource)

    suspend fun explainRetention(storageId: String, source: String = ""): FlexDebugRetention =
        FlexDebugRetention(one("explainRetention", storageId, source))
}
