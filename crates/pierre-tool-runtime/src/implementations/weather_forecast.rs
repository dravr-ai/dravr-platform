// ABOUTME: get_weather_forecast — forecast weather at coordinates, a named place or the athlete's top place
// ABOUTME: dravr-meteo's schema and answer shape, plus the day's daylight and the default place it used
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use crate::annotations::{annotations, Effect, Reach};
use crate::read_subject::DataClass;
use crate::tool_data::ToolData;
use dravr_tronc::dates::civil_clock::zoned_rfc3339;
use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use dravr_tronc::dates::{Timestamp, Zone};
use serde::Serialize;
use serde_json::{json, Value};
use tracing::{info, warn};

use dravr_meteo::arguments;
use dravr_meteo::daylight::{daylight, solar_date, Daylight};
use dravr_meteo::{
    GeocodeError, Geocoder, Location, WeatherError, WeatherProvider, WeatherQuery, WeatherSample,
    When, MAX_PLACE_CHARS, MAX_TIMESTAMPS,
};
use pierre_core::models::{PlaceRef, TenantId};
use pierre_database::repositories::PlaceNameSource;
use pierre_database::RepositoryRegistry;
use pierre_providers::ai_scope;
use pierre_services::athlete_clock::athlete_zone;
use uuid::Uuid;

use crate::activity_detail_store::served_place_name;
use crate::context::ToolExecutionContext;

use crate::conversions::{answers_with, ok_typed, tool_definition, tool_result_to_response};
use crate::runtime::ToolRuntime;
use crate::security::RuntimeTool;
use dravr_tronc::mcp::schema::{Tool, ToolResponse};
use dravr_tronc::mcp::tool::{McpTool, ToolCapabilities, ToolContext};
use pierre_core::errors::AppResult;
use pierre_mcp_schema::{JsonSchema, PropertySchema};
use pierre_tools_core::ToolResult;

/// What `get_weather_forecast` answers with.
///
/// The query as resolved and the provider's sample — dravr-meteo's shape for
/// the tool of the same name — plus `daylight` and `default_place`, which the
/// platform adds (carnet#1486).
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct WeatherForecastResult {
    /// The vendor that produced the sample.
    pub provider: String,
    /// The place a `place` argument resolved to. Absent when the caller gave
    /// coordinates.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub place: Option<ForecastPlace>,
    /// Latitude the forecast was read at.
    pub latitude: f64,
    /// Longitude the forecast was read at.
    pub longitude: f64,
    /// RFC 3339 instant the sample is for. Absent when the caller asked
    /// several `timestamps`: each entry of `forecasts` carries its own.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timestamp: Option<String>,
    /// The forecast for the hour containing `timestamp`. Absent when the
    /// caller asked several `timestamps`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sample: Option<ForecastSample>,
    /// Sunrise and sunset of the place's day, on the athlete's clock. Absent
    /// when the caller asked several `timestamps`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub daylight: Option<ForecastDaylight>,
    /// One entry per hour asked, in the order asked, when the caller gave
    /// `timestamps`. Absent for a single `timestamp`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub forecasts: Option<Vec<ForecastHour>>,
    /// The athlete's training place the forecast was read at, when the
    /// caller gave no location. Absent otherwise.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_place: Option<DefaultPlace>,
    /// Why the answer may not be the place the caller meant: an ambiguous name
    /// took its top-ranked match, or coordinates overrode a `place` given too.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// The place a name resolved to, serialized exactly as dravr-meteo's tool
/// reports it: the name as typed, then its `Place`, then the match count.
///
/// A schema-bearing view: dravr-meteo does not derive `schemars::JsonSchema`,
/// and the tool declares its output schema.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct ForecastPlace {
    /// The name as the caller gave it.
    pub query: String,
    /// The gazetteer's name for the place used.
    pub name: String,
    /// First-level administrative area (region, state, province), when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub admin1: Option<String>,
    /// Country name, when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub country: Option<String>,
    /// ISO 3166-1 alpha-2 country code, when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub country_code: Option<String>,
    /// Latitude of the place, decimal degrees, north-positive.
    pub latitude: f64,
    /// Longitude of the place, decimal degrees, east-positive.
    pub longitude: f64,
    /// Places the name matched; more than one means the top-ranked was used.
    pub matches: usize,
}

/// One hour of a forecast asked for several `timestamps`: its sample and
/// daylight, or why the hour has no data.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct ForecastHour {
    /// RFC 3339 instant the entry is for, as asked.
    pub timestamp: String,
    /// The forecast for the hour containing `timestamp`. Absent when the
    /// vendor has none for it; `error` then says why.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sample: Option<ForecastSample>,
    /// Sunrise and sunset of that hour's day, on the athlete's clock.
    pub daylight: ForecastDaylight,
    /// Why the hour has no sample. Absent when it has one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Sunrise and sunset of the forecast place's solar day.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct ForecastDaylight {
    /// RFC 3339 sunrise on the athlete's clock. Absent on a polar day or
    /// night.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sunrise: Option<String>,
    /// RFC 3339 sunset on the athlete's clock. Absent on a polar day or
    /// night.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sunset: Option<String>,
    /// `day` when the Sun never sets that day, `night` when it never rises.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub polar: Option<String>,
}

/// The athlete's most frequent training place, used when no location was
/// given.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct DefaultPlace {
    /// The place's id.
    pub id: String,
    /// The place's name, when it has one Dravr may serve here.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

/// A training place a forecast may be read at: the coordinates sent, already
/// rounded, and how the answer names the place.
#[derive(Debug, Clone)]
pub struct TrainingPlace {
    /// Latitude sent to the vendor, rounded to 0.01°.
    pub latitude: f64,
    /// Longitude sent to the vendor, rounded to 0.01°.
    pub longitude: f64,
    /// The place as the answer names it.
    pub place: DefaultPlace,
}

/// One forecast hour, serialized exactly as dravr-meteo's `WeatherSample`.
///
/// A schema-bearing view of that type: dravr-meteo does not derive
/// `schemars::JsonSchema`, and the tool declares its output schema.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct ForecastSample {
    /// Air temperature in degrees Celsius.
    pub temperature_celsius: f32,
    /// Relative humidity, 0–100. Absent when the vendor did not report it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub humidity_percentage: Option<f32>,
    /// Wind speed in km/h. Absent when the vendor did not report it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wind_speed_kmh: Option<f32>,
    /// Sky and precipitation, in words.
    pub conditions: String,
}

impl From<WeatherSample> for ForecastSample {
    fn from(sample: WeatherSample) -> Self {
        Self {
            temperature_celsius: sample.temperature_celsius,
            humidity_percentage: sample.humidity_percentage,
            wind_speed_kmh: sample.wind_speed_kmh,
            conditions: sample.conditions,
        }
    }
}

/// Tool returning the weather forecast at a place and hour.
///
/// The one `get_weather_forecast` definition: dravr-meteo's (a timestamp or
/// several timestamps, and either latitude and longitude or a place name to
/// geocode, optionally narrowed by `country_code`). The platform's other weather path
/// (`get_weather_for_activity`) resolves weather for an already-recorded
/// activity; this one forecasts a planned one.
#[derive(Debug)]
pub struct GetWeatherForecastTool;

#[async_trait]
impl McpTool<dyn ToolRuntime> for GetWeatherForecastTool {
    fn definition(&self) -> Tool {
        let mut properties = HashMap::new();
        properties.insert(
            "latitude".to_owned(),
            PropertySchema {
                property_type: "number".to_owned(),
                description: Some(
                    "Decimal degrees, north-positive. Give with longitude, or give place instead"
                        .to_owned(),
                ),
                minimum: Some(-90.0),
                maximum: Some(90.0),
                ..Default::default()
            },
        );
        properties.insert(
            "longitude".to_owned(),
            PropertySchema {
                property_type: "number".to_owned(),
                description: Some(
                    "Decimal degrees, east-positive. Give with latitude, or give place instead"
                        .to_owned(),
                ),
                minimum: Some(-180.0),
                maximum: Some(180.0),
                ..Default::default()
            },
        );
        properties.insert(
            "timestamp".to_owned(),
            PropertySchema {
                property_type: "string".to_owned(),
                description: Some("RFC 3339 instant within the next ~16 days".to_owned()),
                format: Some("date-time".to_owned()),
                ..Default::default()
            },
        );
        properties.insert(
            "timestamps".to_owned(),
            PropertySchema {
                property_type: "array".to_owned(),
                description: Some(
                    "Several RFC 3339 instants at the same location, answered in one call — \
                     every session of a plan. Give this or timestamp, not both"
                        .to_owned(),
                ),
                items: Some(Box::new(PropertySchema {
                    property_type: "string".to_owned(),
                    format: Some("date-time".to_owned()),
                    ..Default::default()
                })),
                min_items: Some(1),
                max_items: Some(MAX_TIMESTAMPS as u64),
                ..Default::default()
            },
        );
        properties.insert(
            "place".to_owned(),
            PropertySchema {
                property_type: "string".to_owned(),
                description: Some(
                    "Place name instead of coordinates. A region and country written out after \
                     it (\"Paris, Texas, United States\") choose among same-named places; an \
                     abbreviation chooses nothing. Ignored when latitude and longitude are given"
                        .to_owned(),
                ),
                min_length: Some(1),
                max_length: Some(MAX_PLACE_CHARS as u64),
                ..Default::default()
            },
        );
        properties.insert(
            "country_code".to_owned(),
            PropertySchema {
                property_type: "string".to_owned(),
                description: Some(
                    "ISO 3166-1 alpha-2 country narrowing place, e.g. \"FR\"".to_owned(),
                ),
                pattern: Some("^[A-Za-z]{2}$".to_owned()),
                ..Default::default()
            },
        );

        // Which of coordinates or place, and which of timestamp or
        // timestamps, is given is checked at run time, not by the schema: a
        // top-level `oneOf`/`anyOf` is refused by several LLM function-calling
        // APIs, which would drop the tool for every agent behind one of them.
        let schema = JsonSchema {
            schema_type: "object".to_owned(),
            properties: Some(properties.into_iter().collect()),
            ..Default::default()
        };
        answers_with::<WeatherForecastResult>(tool_definition(
            "get_weather_forecast",
            &format!(
                "Forecast weather (temperature, humidity, wind, conditions) for the hour of a \
                 timestamp up to about 16 days ahead. Call it for every outdoor session you \
                 plan, a route included, at the session's hour; for a plan, one call with every \
                 session's hour in timestamps (up to {MAX_TIMESTAMPS}). Give the location as \
                 latitude and longitude, or as a place name (optionally narrowed by \
                 country_code). For a place, the output names the town used and says when an \
                 ambiguous name took the top-ranked match. Omit the location for the athlete's \
                 most frequent training place (Dravr's own app and chats only). The output \
                 carries that day's sunrise and sunset, on the athlete's clock, for each hour."
            ),
            schema,
            // Hits the Open-Meteo forecast API (external infrastructure).
            annotations("Get weather forecast", Effect::ReadOnly, Reach::OpenWorld),
        ))
    }

    fn capabilities(&self) -> ToolCapabilities {
        // Auth-gated read tool: it's an agent feature used in authenticated chat,
        // so it requires a valid bearer token to both discover and call.
        ToolCapabilities::REQUIRES_AUTH | ToolCapabilities::READS_DATA
    }

    async fn execute(
        &self,
        state: &Arc<dyn ToolRuntime>,
        ctx: &ToolContext,
        args: Value,
    ) -> ToolResponse {
        let context = ToolExecutionContext::from_tronc(state, ctx);
        let result = async {
            // The context's forecast provider and its one place geocoder: a
            // place resolves here exactly as it does for discover_routes and
            // the weather backfill (carnet#920).
            let weather = state.weather();
            let zone = athlete_zone(state.repos(), context.user_id).await;
            if let Some(place) = default_for(&context, &args).await? {
                return forecast_at_place(weather.forecast()?, &args, &zone, place).await;
            }
            forecast(weather.forecast()?, weather.geocoder()?, &args, &zone).await
        };
        tool_result_to_response(result.await)
    }
}

/// The athlete's training place a forecast with no location is read at.
///
/// `None` when a location was given, or where whose place to use is
/// ambiguous or not Dravr's to send — an external transport, a coach's read
/// of an athlete, a turn other people read — or when the athlete has none.
async fn default_for(
    context: &ToolExecutionContext,
    args: &Value,
) -> AppResult<Option<TrainingPlace>> {
    let located = ["latitude", "longitude", "place"]
        .iter()
        .any(|name| arguments::given(args, name));
    if located
        || !may_use_athlete_places(
            ai_scope::withholds_athlete_only_fields(),
            context.turn_direct_message,
        )
    {
        return Ok(None);
    }
    let Some(tenant) = context.tenant_id else {
        return Ok(None);
    };
    default_place(
        context.resources.repos(),
        TenantId::from_uuid(tenant),
        context.user_id,
    )
    .await
}

/// Whether a read may use the athlete's places: a forecast with no location
/// defaults to their place, and a route search offers their own loops.
///
/// Not on an external transport nor a coach's read (`withholds_athlete_only`
/// — the centroid is derived from provider data, the same reason automatic
/// place names are first-party only), and not on a turn other people read
/// (`turn_direct_message == Some(false)`), where whose place is meant is
/// ambiguous.
pub(super) const fn may_use_athlete_places(
    withholds_athlete_only: bool,
    turn_direct_message: Option<bool>,
) -> bool {
    !withholds_athlete_only && !matches!(turn_direct_message, Some(false))
}

/// The athlete's most frequent training place, its centroid rounded to 0.01°.
///
/// Most workouts wins, ties on the lowest id. A 0.01° cell is about a
/// kilometre, so the weather vendor learns a cell rather than the point
/// (carnet#1486). `None` when the athlete has no place.
///
/// # Errors
///
/// Returns the repository error when the places cannot be read.
pub async fn default_place(
    repos: &RepositoryRegistry,
    tenant_id: TenantId,
    user_id: Uuid,
) -> AppResult<Option<TrainingPlace>> {
    let places = repos.athlete_places.list(&tenant_id, user_id).await?;
    let top = places.into_iter().min_by(|a, b| {
        b.activity_count
            .cmp(&a.activity_count)
            .then_with(|| a.id.cmp(&b.id))
    });
    Ok(top.map(|top| {
        let athlete_named = top.name_source == Some(PlaceNameSource::Athlete);
        let name = served_place_name(&PlaceRef {
            id: top.id.clone(),
            name: top.name,
            athlete_named,
        });
        TrainingPlace {
            latitude: round2(top.centroid_lat),
            longitude: round2(top.centroid_lon),
            place: DefaultPlace { id: top.id, name },
        }
    }))
}

/// `degrees` rounded to 0.01°.
fn round2(degrees: f64) -> f64 {
    (degrees * 100.0).round() / 100.0
}

/// Forecast at the athlete's training `place`, for the `timestamp` or
/// `timestamps` in `args`, with each day's daylight on `zone`.
///
/// # Errors
///
/// Only when the result fails to serialize.
pub async fn forecast_at_place(
    provider: &dyn WeatherProvider,
    args: &Value,
    zone: &Zone,
    place: TrainingPlace,
) -> AppResult<ToolResult> {
    let when = match arguments::parse_when(args) {
        Ok(when) => when,
        Err(err) => return Ok(refusal(err.message())),
    };
    let note =
        Some("no location given: used the athlete's most frequent training place".to_owned());
    fetch(
        provider,
        (place.latitude, place.longitude),
        when,
        Found {
            place: None,
            note,
            default_place: Some(place.place),
        },
        zone,
    )
    .await
}

/// Run a forecast query against `provider` for the `timestamp` or `timestamps`
/// in `args`, and render the samples.
///
/// The location is coordinates, or a place name `geocoder` resolves first;
/// each day's daylight is printed on `zone`, the athlete's clock. Anything else
/// is the error an agent can act on.
///
/// # Errors
///
/// Only when the result fails to serialize; a bad argument, an unknown place or
/// a vendor failure is a [`ToolResult::error`] the agent reads.
pub async fn forecast(
    provider: &dyn WeatherProvider,
    geocoder: &dyn Geocoder,
    args: &Value,
    zone: &Zone,
) -> AppResult<ToolResult> {
    let location = match arguments::parse_location(args) {
        Ok(location) => location,
        Err(err) => return Ok(refusal(err.message())),
    };
    let when = match arguments::parse_when(args) {
        Ok(when) => when,
        Err(err) => return Ok(refusal(err.message())),
    };
    match location {
        Location::Coordinates {
            latitude,
            longitude,
            place_ignored,
        } => {
            let note = place_ignored.then(|| {
                "place was ignored: latitude and longitude were given, and coordinates win"
                    .to_owned()
            });
            fetch(
                provider,
                (latitude, longitude),
                when,
                Found {
                    place: None,
                    note,
                    default_place: None,
                },
                zone,
            )
            .await
        }
        Location::Place(place) => match geocoder.resolve(&place).await {
            Ok(resolution) => {
                let note = (resolution.matches > 1).then(|| {
                    format!(
                        "\"{}\" matched {} places; used the top-ranked one, {}. Pass country_code, or latitude and longitude, for a different one",
                        place.name,
                        resolution.matches,
                        arguments::describe(&resolution.place)
                    )
                });
                let point = (resolution.place.latitude, resolution.place.longitude);
                let resolved = resolution.place;
                let answer = ForecastPlace {
                    query: place.name,
                    name: resolved.name,
                    admin1: resolved.admin1,
                    country: resolved.country,
                    country_code: resolved.country_code,
                    latitude: resolved.latitude,
                    longitude: resolved.longitude,
                    matches: resolution.matches,
                };
                fetch(
                    provider,
                    point,
                    when,
                    Found {
                        place: Some(answer),
                        note,
                        default_place: None,
                    },
                    zone,
                )
                .await
            }
            Err(GeocodeError::NotFound { place }) => Ok(refusal(&format!(
                "no place named \"{place}\" was found — check the spelling, give the name alone (a country goes in country_code), or pass latitude and longitude"
            ))),
            Err(err) => {
                warn!(error = %err, "get_weather_forecast: place lookup failed");
                Ok(refusal(&format!(
                    "could not look up place \"{}\": {err}",
                    place.name
                )))
            }
        },
    }
}

/// The error an agent reads, in the shape every refusal of this tool takes.
fn refusal(message: &str) -> ToolResult {
    ToolResult::error(json!({ "error": message }))
}

/// How a forecast's location was found: the place a name resolved to, the
/// training place used for none, and why the answer may not be the place
/// meant.
struct Found {
    place: Option<ForecastPlace>,
    note: Option<String>,
    default_place: Option<DefaultPlace>,
}

/// Look the hours `when` names up at `point` and render them, each with its
/// day's daylight on `zone`, or the error.
///
/// Several hours go to the provider as one batch, which dravr-meteo's
/// forecast answers with one request per point.
async fn fetch(
    provider: &dyn WeatherProvider,
    (latitude, longitude): (f64, f64),
    when: When,
    found: Found,
    zone: &Zone,
) -> AppResult<ToolResult> {
    let timestamps = match when {
        When::One(timestamp) => {
            return fetch_one(
                provider,
                WeatherQuery {
                    latitude,
                    longitude,
                    timestamp,
                },
                found,
                zone,
            )
            .await;
        }
        When::Many(timestamps) => timestamps,
    };
    let queries: Vec<WeatherQuery> = timestamps
        .into_iter()
        .map(|timestamp| WeatherQuery {
            latitude,
            longitude,
            timestamp,
        })
        .collect();
    info!(
        latitude,
        longitude,
        hours = queries.len(),
        "get_weather_forecast: querying the forecast"
    );
    let results = provider.weather_at_many(&queries).await;
    // A vendor failure is logged once per call, not once per hour: the hours
    // at one point share one request, so they share its error.
    let mut failed = 0_usize;
    let mut first_failure = None;
    let forecasts: Vec<ForecastHour> = queries
        .iter()
        .zip(results)
        .map(|(query, result)| {
            let (sample, error) = match result {
                Ok(sample) => (Some(sample.into()), None),
                Err(err) => {
                    let message = arguments::unavailable(provider.name(), &err);
                    if !matches!(err, WeatherError::DataUnavailable) {
                        failed += 1;
                        first_failure.get_or_insert(err);
                    }
                    (None, Some(message))
                }
            };
            ForecastHour {
                timestamp: query.timestamp.to_rfc3339(),
                sample,
                daylight: forecast_daylight(query, zone),
                error,
            }
        })
        .collect();
    if let Some(err) = first_failure {
        warn!(error = %err, hours = failed, "get_weather_forecast: forecast lookup failed");
    }
    ok_typed(
        "get_weather_forecast",
        WeatherForecastResult {
            provider: provider.name().to_owned(),
            place: found.place,
            latitude,
            longitude,
            timestamp: None,
            sample: None,
            daylight: None,
            forecasts: Some(forecasts),
            default_place: found.default_place,
            note: found.note,
        },
    )
}

/// Look one query up and render the sample with its day's daylight on
/// `zone`, or the error.
async fn fetch_one(
    provider: &dyn WeatherProvider,
    query: WeatherQuery,
    found: Found,
    zone: &Zone,
) -> AppResult<ToolResult> {
    info!(
        latitude = query.latitude,
        longitude = query.longitude,
        timestamp = %query.timestamp,
        "get_weather_forecast: querying the forecast"
    );
    match provider.weather_at(query).await {
        Ok(sample) => ok_typed(
            "get_weather_forecast",
            WeatherForecastResult {
                provider: provider.name().to_owned(),
                place: found.place,
                latitude: query.latitude,
                longitude: query.longitude,
                timestamp: Some(query.timestamp.to_rfc3339()),
                sample: Some(sample.into()),
                daylight: Some(forecast_daylight(&query, zone)),
                forecasts: None,
                default_place: found.default_place,
                note: found.note,
            },
        ),
        Err(err) => {
            if !matches!(err, WeatherError::DataUnavailable) {
                warn!(error = %err, "get_weather_forecast: forecast lookup failed");
            }
            Ok(refusal(&arguments::unavailable(provider.name(), &err)))
        }
    }
}

/// Sunrise and sunset of the place's solar day at the instant `query` reads,
/// computed at the coordinates it reads, printed on `zone`.
fn forecast_daylight(query: &WeatherQuery, zone: &Zone) -> ForecastDaylight {
    let day = solar_date(query.timestamp, query.longitude);
    let on_clock = |instant: Timestamp| Some(zoned_rfc3339(instant, zone));
    match daylight(query.latitude, query.longitude, day) {
        Daylight::Day { sunrise, sunset } => ForecastDaylight {
            sunrise: on_clock(sunrise),
            sunset: on_clock(sunset),
            polar: None,
        },
        Daylight::PolarDay => ForecastDaylight {
            sunrise: None,
            sunset: None,
            polar: Some("day".to_owned()),
        },
        Daylight::PolarNight => ForecastDaylight {
            sunrise: None,
            sunset: None,
            polar: Some("night".to_owned()),
        },
    }
}

/// Create weather-forecast tools for registration.
#[must_use]
pub fn create_weather_forecast_tools() -> Vec<Box<dyn RuntimeTool>> {
    vec![Box::new(GetWeatherForecastTool)]
}

// Guardian security classifications (see `crate::security`). Co-located here so
// each impl sits under this module's existing feature gate; the compiler forces
// every registered tool to classify (the registry stores `Arc<dyn RuntimeTool>`).
crate::declare_security!(
    GetWeatherForecastTool => empty,
    reads: ToolData::of(DataClass::NoSubject, &[]),
);

#[cfg(test)]
mod tests {

    use super::*;

    #[test]
    fn a_centroid_is_rounded_to_the_hundredth_of_a_degree() {
        assert!(
            (round2(45.507_49) - 45.51).abs() < 1e-9,
            "bug: 45.50749 rounds to 45.51"
        );
        assert!(
            (round2(-73.572_51) + 73.57).abs() < 1e-9,
            "bug: -73.57251 rounds to -73.57"
        );
    }

    #[test]
    fn only_dravrs_own_one_to_one_surfaces_default_to_the_place() {
        assert!(
            may_use_athlete_places(false, Some(true)),
            "bug: a direct chat turn defaults"
        );
        assert!(
            may_use_athlete_places(false, None),
            "bug: an app call outside a turn defaults"
        );
        assert!(
            !may_use_athlete_places(false, Some(false)),
            "bug: a turn other people read must not default"
        );
        assert!(
            !may_use_athlete_places(true, Some(true)),
            "bug: an external transport or a coach's read must not default"
        );
    }

    #[test]
    fn daylight_is_printed_on_the_athletes_clock() {
        let query = WeatherQuery {
            latitude: 45.50,
            longitude: -73.57,
            timestamp: Timestamp::parse_from_rfc3339("2026-06-21T16:00:00Z").unwrap(),
        };
        let shown = forecast_daylight(&query, &Zone::from_name("America/Montreal").unwrap());
        let sunset = shown.sunset.expect("bug: Montréal has a sunset in June");
        assert!(
            sunset.starts_with("2026-06-21T20:4") && sunset.ends_with("-04:00"),
            "bug: the sunset must read on the athlete's clock: {sunset}"
        );
        assert_eq!(shown.polar, None, "bug: Montréal has no polar day in June");
    }
}
