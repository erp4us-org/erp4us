"""Verify typed, scoped Master Data writes and retain exact readback checkpoints."""

import json
from concurrent.futures import ThreadPoolExecutor
from threading import Barrier
from uuid import uuid4

from identity_fixture import ORGANIZATION, OTHER_ORGANIZATION, OTHER_TENANT, TENANT, token


def exercise(request):
    reader = token(subject="synthetic-classification-reader")
    steward = token(subject="synthetic-classification-steward")
    assigner = token(subject="synthetic-classification-assigner")
    legacy_reader = token(subject="synthetic-reader")
    checkpoints = {}

    def put(path, payload, expected=201, **options):
        default = assigner if path.startswith("/v1/articles/") else steward
        bearer = options.pop("bearer", default)
        status, headers, result = request(path, json.dumps(payload).encode(), method="PUT",
                                          bearer=bearer, **options)
        assert status == expected, (path, status, result)
        assert headers["Cache-Control"] == "no-store"
        if status == 201:
            assert result == payload
        else:
            assert result["status"] == expected

    def retain(path, payload, *, location=None):
        status, headers, result = request(path, bearer=reader)
        assert (status, result) == (200, payload), (path, status, result)
        assert headers["Cache-Control"] == "no-store"
        assert headers.get("Content-Location") == location
        checkpoints[path] = (result, location)

    def register_article(name, **options):
        status, headers, result = request("/v1/articles:register", json.dumps({
            "sku": f"CLASS-{uuid4().hex[:16].upper()}", "name": name,
        }).encode(), **options)
        assert status == 201, (status, result)
        return headers["Location"], result

    def attribute_path(key):
        return f"/v1/classification/attributes/{key}"

    def class_path(key, revision):
        return f"/v1/classification/classes/{key}/revisions/{revision}"

    def slot(key, required):
        return {"attribute_id": key, "required": required}

    def value(key, kind, nominal, **fields):
        return {"attribute_id": key, "nominal": {"type": kind, "value": nominal, **fields}}

    def register_unit(code, scope=(TENANT, ORGANIZATION)):
        status, _, result = request("/v1/units:register", json.dumps({"code": code}).encode(),
                                    bearer=steward, scope=scope)
        assert status in (201, 409), (status, result)

    material, mass, thread, poles = (str(uuid4()) for _ in range(4))
    screw_class, motor_class = str(uuid4()), str(uuid4())
    screw, legacy_screw = register_article("Stainless steel screw")
    motor, _ = register_article("Motor")
    service, _ = register_article("Engineering consultation")
    screw_current = f"{screw}/classification"
    screw_first = f"{screw_current}/revisions/1"
    screw_second = f"{screw_current}/revisions/2"
    motor_first = f"{motor}/classification/revisions/1"
    assert request(screw_current, bearer=reader)[0] == 404
    assert request(f"{service}/classification", bearer=reader)[0] == 404

    register_unit("G")
    definitions = {
        material: {"name": "Material", "constraint": {"type": "enum", "allowed_values": ["Stainless steel", "Brass"]}},
        mass: {"name": "Nominal mass", "constraint": {"type": "decimal", "unit": "G"}},
        thread: {"name": "Thread", "constraint": {"type": "text"}},
        poles: {"name": "Pole pairs", "constraint": {"type": "integer"}},
    }
    mass_path = attribute_path(mass)
    material_path = attribute_path(material)
    put(mass_path, definitions[mass], 401, bearer=None)
    put(mass_path, definitions[mass], 403, bearer=reader)
    put(mass_path, definitions[mass], 403, bearer=assigner)
    put(mass_path, {"name": "Mass", "constraint": {"type": "decimal", "unit": "G", "extra": 1}}, 422)
    put(material_path, {"name": "Material", "constraint": {"type": "enum", "allowed_values": ["Brass", "Brass"]}}, 422)
    foreign_unit = f"X{uuid4().hex[:10].upper()}"
    register_unit(foreign_unit, (TENANT, OTHER_ORGANIZATION))
    put(mass_path, {"name": "Foreign mass", "constraint": {"type": "decimal", "unit": foreign_unit}}, 422)
    for key, definition in definitions.items():
        put(attribute_path(key), definition)
        retain(attribute_path(key), definition)
    put(material_path, {**definitions[material], "name": "Modified material"}, 409)

    screw_v1 = {"name": "Screw", "attributes": [slot(material, True), slot(mass, False), slot(thread, False)]}
    screw_v2 = {**screw_v1, "attributes": [slot(material, True), slot(mass, True), slot(thread, False)]}
    motor_v1 = {"name": "Motor", "attributes": [slot(poles, True), slot(material, False)]}
    put(class_path(screw_class, 2), screw_v2, 409)
    put(class_path(screw_class, 1), {**screw_v1, "attributes": [[material, True]]}, 422)
    put(class_path(screw_class, 1), {**screw_v1, "attributes": [slot(material, True), slot(material, False)]}, 422)
    put(class_path(screw_class, 1), screw_v1)
    put(class_path(screw_class, 1), screw_v2, 409)
    put(class_path(motor_class, 1), motor_v1)

    without_mass = {"class_id": screw_class, "class_revision": 1,
                    "values": [value(material, "enum", "Stainless steel"), value(thread, "text", "M8")]}
    with_mass = {"class_id": screw_class, "class_revision": 2,
                 "values": [*without_mass["values"], value(mass, "decimal", "8.5", unit="G")]}
    put(screw_first, without_mass, 403, bearer=reader)
    put(screw_first, without_mass, 403, bearer=steward)
    put(screw_first, without_mass, 403, bearer=legacy_reader)
    put(screw_first, with_mass, 422)  # Revision 2 has not been published.
    for invalid_values in (
        [],
        [value(material, "enum", "Copper")],
        [value(material, "text", "Stainless steel")],
        [*without_mass["values"], value(material, "enum", "Brass")],
        [*without_mass["values"], value(poles, "integer", 2)],
        [*without_mass["values"], value(mass, "decimal", "8.5", unit="KG")],
        [*without_mass["values"], value(mass, "decimal", "8.0000001", unit="G")],
        [*without_mass["values"], value(mass, "decimal", 8.5, unit="G")],
        [*without_mass["values"], value(mass, "decimal", None, unit="G")],
        [[material, {"type": "enum", "value": "Brass"}]],
    ):
        put(screw_first, {**without_mass, "values": invalid_values}, 422)
    assert request(screw_current, bearer=reader)[0] == 404
    put(screw_first, without_mass)
    retain(screw_first, without_mass, location=screw_first)
    retain(screw_current, without_mass, location=screw_first)

    put(class_path(screw_class, 2), screw_v2)
    retain(class_path(screw_class, 1), screw_v1)
    retain(class_path(screw_class, 2), screw_v2)
    retain(class_path(motor_class, 1), motor_v1)
    put(screw_second, {**without_mass, "class_revision": 2}, 422)
    put(screw_second, {**without_mass, "class_id": motor_class}, 422)
    put(screw_second, with_mass)
    put(screw_second, with_mass, 409)  # Exact replay is recoverable by GET.
    put(f"{screw_current}/revisions/3", without_mass, 422)  # Cannot downgrade the pinned revision.
    retain(screw_current, with_mass, location=screw_second)
    retain(screw_second, with_mass, location=screw_second)

    # Competing writes of the same assignment revision cannot overwrite each other.
    motor_assignment = {"class_id": motor_class, "class_revision": 1, "values": [value(poles, "integer", 2)]}
    alternate = {**motor_assignment, "values": [value(poles, "integer", 4)]}
    barrier = Barrier(2, timeout=5)

    def compete(candidate):
        barrier.wait()
        return request(motor_first, json.dumps(candidate).encode(), bearer=assigner, method="PUT")

    with ThreadPoolExecutor(max_workers=2) as pool:
        results = list(pool.map(compete, (motor_assignment, alternate)))
    assert sorted(result[0] for result in results) == [201, 409], results
    retain(motor_first, next(result[2] for result in results if result[0] == 201), location=motor_first)
    known_zero = {**motor_assignment, "values": [value(poles, "integer", 0)]}
    motor_second = f"{motor}/classification/revisions/2"
    put(motor_second, known_zero)
    retain(motor_second, known_zero, location=motor_second)

    foreign_writer = token(subject="synthetic-registration")
    for scope in ((TENANT, OTHER_ORGANIZATION), (OTHER_TENANT, ORGANIZATION)):
        for path in (material_path, class_path(screw_class, 1), screw_current, screw_first):
            assert request(path, bearer=reader, scope=scope)[0] == 404
        put(screw_first, without_mass, 404, scope=scope)
        put(class_path(screw_class, 1), screw_v1, 422, scope=scope)
        foreign_article, _ = register_article("Foreign screw", bearer=foreign_writer, scope=scope)
        put(f"{foreign_article}/classification/revisions/1", without_mass, 422, scope=scope)
        # A caller-chosen UUID can exist independently in a different scope.
        put(material_path, {**definitions[material], "name": "Foreign material"}, scope=scope)
        retain(material_path, definitions[material])
    assert request(screw_current, bearer=legacy_reader)[0] == 403
    assert request(screw, bearer=legacy_reader)[2] == legacy_screw
    print("Typed Article classification, validation, concurrency and scope checks passed")
    return checkpoints


def verify_persisted(request, checkpoints, **options):
    reader = token(subject="synthetic-classification-reader")
    for path, (expected, location) in checkpoints.items():
        status, headers, result = request(path, bearer=reader, **options)
        assert (status, result) == (200, expected), (path, status, result)
        assert headers.get("Content-Location") == location
    print("Article classification persisted with exact historical and current revisions")
